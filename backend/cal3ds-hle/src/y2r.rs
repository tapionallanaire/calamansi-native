// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/cam (y2r_u). Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-cam-y2r`: CAM cameras and the Y2R service.
//!
//! `y2r:u`: the picture format converter. The conversion itself is `y2r_convert`.

use crate::y2r_convert;
use bytemuck::{Pod, Zeroable};
use cal3ds_api::{KRef, KResult, ResultCode, State, StateError, StateReader, StateWriter, VAddr};
use cal3ds_kernel::Machine;
use cal3ds_kernel::errors::INVALID_HANDLE;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::objects::Reset;
use cal3ds_kernel::process::Process;
use cal3ds_kernel::timing::EventId;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum InputFormat {
    Yuv422Indiv8,
    Yuv420Indiv8,
    Yuv422Indiv16,
    Yuv420Indiv16,
    Yuyv422Interleaved,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum OutputFormat {
    Rgba8,
    Rgb8,
    Rgb5A1,
    Rgb565,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Rotation {
    None,
    Clockwise90,
    Clockwise180,
    Clockwise270,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum BlockAlignment {
    Linear,
    Block8x8,
}

/// Where the converter reads or writes. `address` is in the address space of the process that set it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct ConversionBuffer {
    pub address: u32,
    pub image_size: u32,
    pub transfer_unit: u16,
    pub gap: u16,
}

/// Everything one conversion needs.
#[derive(Clone, Copy, Debug)]
pub struct ConversionConfig {
    pub input_format: InputFormat,
    pub output_format: OutputFormat,
    pub rotation: Rotation,
    pub alignment: BlockAlignment,
    pub input_line_width: u16,
    pub input_lines: u16,
    pub coefficients: [i16; 8],
    pub alpha: u16,
    pub source_y: ConversionBuffer,
    pub source_u: ConversionBuffer,
    pub source_v: ConversionBuffer,
    pub source_yuyv: ConversionBuffer,
    pub destination: ConversionBuffer,
}

/// One conversion takes as long at least, in cycles. Without it the opening movie of the FIFA games runs into a race.
const CONVERSION_CYCLES: i64 = 50_000;
/// ITU Rec. 601 and 709, then both with scaling.
const STANDARD_COEFFICIENTS: [[i16; 8]; 4] = [
    [0x100, 0x166, 0xB6, 0x58, 0x1C5, -0x166F, 0x10EE, -0x1C5B],
    [0x100, 0x193, 0x77, 0x2F, 0x1DB, -0x1933, 0xA7C, -0x1D51],
    [0x12A, 0x198, 0xD0, 0x64, 0x204, -0x1BDE, 0x10F2, -0x229B],
    [0x12A, 0x1CA, 0x88, 0x36, 0x21C, -0x1F04, 0x99C, -0x2421],
];
const OUT_OF_RANGE: ResultCode = ResultCode(0xE0E0_53FD);
const INVALID_ENUM: ResultCode = ResultCode(0xE0E0_53ED);

/// What a number stands for.
pub(crate) trait Numbered: Copy + 'static {
    const ALL: &'static [Self];
}
#[rustfmt::skip]
impl Numbered for InputFormat {
    const ALL: &'static [Self] = &[
        Self::Yuv422Indiv8, Self::Yuv420Indiv8, Self::Yuv422Indiv16, Self::Yuv420Indiv16, Self::Yuyv422Interleaved,
    ];
}
impl Numbered for OutputFormat {
    const ALL: &'static [Self] = &[Self::Rgba8, Self::Rgb8, Self::Rgb5A1, Self::Rgb565];
}
impl Numbered for Rotation {
    const ALL: &'static [Self] = &[Self::None, Self::Clockwise90, Self::Clockwise180, Self::Clockwise270];
}
impl Numbered for BlockAlignment {
    const ALL: &'static [Self] = &[Self::Linear, Self::Block8x8];
}
/// Numbers that stand for nothing leave the setting as it was. The C++ keeps them and fails at the conversion.
pub(crate) fn choose<T: Numbered>(slot: &mut T, raw: u8) {
    match T::ALL.get(usize::from(raw)) {
        Some(value) => *slot = *value,
        None => log::error!("{} has no {raw}", std::any::type_name::<T>()),
    }
}

/// `SetPackageParameter`.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct Package {
    input_format: u8,
    output_format: u8,
    rotation: u8,
    alignment: u8,
    input_line_width: u16,
    input_lines: u16,
    standard_coefficient: u8,
    padding: u8,
    alpha: u16,
}

pub struct Y2r {
    config: ConversionConfig,
    dithering_weights: [u16; 16],
    spacial_dithering: bool,
    temporal_dithering: bool,
    transfer_end_interrupt: bool,
    busy: bool,
    completed: KRef,
    completion: EventId,
}
impl Module for Y2r {
    const NAME: &'static str = "Y2R";
    const PORTS: &'static [Port<Self>] =
        &[Port { name: "y2r:u", kind: PortKind::Service, max_sessions: 1, commands: Y2R_U }];

    fn create(m: &mut Machine) -> Self {
        let completion = m.register_event("Y2R Completion Signal Event", |m, _, _| {
            m.with::<Self, _>(|y2r, m| {
                m.signal(y2r.completed.id());
                y2r.busy = false;
            });
        });
        Self {
            config: ConversionConfig { input_line_width: 0, input_lines: 0, ..ConversionConfig::INITIAL },
            dithering_weights: [0; 16],
            spacial_dithering: false,
            temporal_dithering: false,
            transfer_end_interrupt: false,
            busy: false,
            completed: m.kernel.create_event(Reset::OneShot, "Y2R:Completed"),
            completion,
        }
    }
}
impl State for Y2r {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"Y2R ", 1, |w| {
            let c = &self.config;
            w.pod(&[c.input_format as u8, c.output_format as u8, c.rotation as u8, c.alignment as u8]);
            w.pod(&[c.input_line_width, c.input_lines, c.alpha]);
            w.pod(&c.coefficients);
            for buffer in [&c.source_y, &c.source_u, &c.source_v, &c.source_yuyv, &c.destination] {
                w.pod(&[buffer.address, buffer.image_size]);
                w.pod(&[buffer.transfer_unit, buffer.gap]);
            }
            w.pod(&self.dithering_weights);
            [self.spacial_dithering, self.temporal_dithering, self.transfer_end_interrupt, self.busy]
                .into_iter()
                .for_each(|flag| w.flag(flag));
            w.object(Some(&self.completed));
        });
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        r.section(*b"Y2R ", |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            let c = &mut self.config;
            let formats: [u8; 4] = r.pod()?;
            choose(&mut c.input_format, formats[0]);
            choose(&mut c.output_format, formats[1]);
            choose(&mut c.rotation, formats[2]);
            choose(&mut c.alignment, formats[3]);
            [c.input_line_width, c.input_lines, c.alpha] = r.pod()?;
            c.coefficients = r.pod()?;
            for buffer in [&mut c.source_y, &mut c.source_u, &mut c.source_v, &mut c.source_yuyv, &mut c.destination] {
                [buffer.address, buffer.image_size] = r.pod()?;
                [buffer.transfer_unit, buffer.gap] = r.pod()?;
            }
            self.dithering_weights = r.pod()?;
            for flag in [
                &mut self.spacial_dithering,
                &mut self.temporal_dithering,
                &mut self.transfer_end_interrupt,
                &mut self.busy,
            ] {
                *flag = r.flag()?;
            }
            self.completed = r.object()?.ok_or(StateError::Invalid("y2r:u without its event"))?;
            Ok(())
        })
    }
}
impl ConversionConfig {
    /// After `DriverInitialize`.
    const INITIAL: Self = {
        let none = ConversionBuffer { address: 0, image_size: 0, transfer_unit: 0, gap: 0 };
        Self {
            input_format: InputFormat::Yuv422Indiv8,
            output_format: OutputFormat::Rgba8,
            rotation: Rotation::None,
            alignment: BlockAlignment::Linear,
            input_line_width: 1024,
            input_lines: 1024,
            coefficients: [0; 8],
            alpha: 0,
            source_y: none,
            source_u: none,
            source_v: none,
            source_yuyv: none,
            destination: none,
        }
    };
    fn set_input_line_width(&mut self, width: u16) -> KResult {
        if width == 0 || width > 1024 || !width.is_multiple_of(8) {
            return Err(OUT_OF_RANGE);
        }
        self.input_line_width = width;
        Ok(())
    }
    fn set_input_lines(&mut self, lines: u16) -> KResult {
        match lines {
            0 | 1025.. => return Err(OUT_OF_RANGE),
            // The console's module forgets to set the register, so the last value counts.
            1024 => {}
            _ => self.input_lines = lines,
        }
        Ok(())
    }
    fn set_standard_coefficient(&mut self, index: u8) -> KResult {
        self.coefficients = *STANDARD_COEFFICIENTS.get(usize::from(index)).ok_or(INVALID_ENUM)?;
        Ok(())
    }
}

static Y2R_U: &[Command<Y2r>] = &[
    Command { id: 0x0001, name: "SetInputFormat", run: Some(Y2r::set_input_format) },
    Command { id: 0x0002, name: "GetInputFormat", run: Some(Y2r::get_input_format) },
    Command { id: 0x0003, name: "SetOutputFormat", run: Some(Y2r::set_output_format) },
    Command { id: 0x0004, name: "GetOutputFormat", run: Some(Y2r::get_output_format) },
    Command { id: 0x0005, name: "SetRotation", run: Some(Y2r::set_rotation) },
    Command { id: 0x0006, name: "GetRotation", run: Some(Y2r::get_rotation) },
    Command { id: 0x0007, name: "SetBlockAlignment", run: Some(Y2r::set_block_alignment) },
    Command { id: 0x0008, name: "GetBlockAlignment", run: Some(Y2r::get_block_alignment) },
    Command { id: 0x0009, name: "SetSpacialDithering", run: Some(Y2r::set_spacial_dithering) },
    Command { id: 0x000A, name: "GetSpacialDithering", run: Some(Y2r::get_spacial_dithering) },
    Command { id: 0x000B, name: "SetTemporalDithering", run: Some(Y2r::set_temporal_dithering) },
    Command { id: 0x000C, name: "GetTemporalDithering", run: Some(Y2r::get_temporal_dithering) },
    Command { id: 0x000D, name: "SetTransferEndInterrupt", run: Some(Y2r::set_transfer_end_interrupt) },
    Command { id: 0x000E, name: "GetTransferEndInterrupt", run: Some(Y2r::get_transfer_end_interrupt) },
    Command { id: 0x000F, name: "GetTransferEndEvent", run: Some(Y2r::get_transfer_end_event) },
    Command { id: 0x0010, name: "SetSendingY", run: Some(Y2r::set_sending_y) },
    Command { id: 0x0011, name: "SetSendingU", run: Some(Y2r::set_sending_u) },
    Command { id: 0x0012, name: "SetSendingV", run: Some(Y2r::set_sending_v) },
    Command { id: 0x0013, name: "SetSendingYUYV", run: Some(Y2r::set_sending_yuyv) },
    Command { id: 0x0014, name: "IsFinishedSendingYuv", run: Some(Y2r::is_finished_sending_yuv) },
    Command { id: 0x0015, name: "IsFinishedSendingY", run: Some(Y2r::is_finished_sending_y) },
    Command { id: 0x0016, name: "IsFinishedSendingU", run: Some(Y2r::is_finished_sending_u) },
    Command { id: 0x0017, name: "IsFinishedSendingV", run: Some(Y2r::is_finished_sending_v) },
    Command { id: 0x0018, name: "SetReceiving", run: Some(Y2r::set_receiving) },
    Command { id: 0x0019, name: "IsFinishedReceiving", run: Some(Y2r::is_finished_receiving) },
    Command { id: 0x001A, name: "SetInputLineWidth", run: Some(Y2r::set_input_line_width) },
    Command { id: 0x001B, name: "GetInputLineWidth", run: Some(Y2r::get_input_line_width) },
    Command { id: 0x001C, name: "SetInputLines", run: Some(Y2r::set_input_lines) },
    Command { id: 0x001D, name: "GetInputLines", run: Some(Y2r::get_input_lines) },
    Command { id: 0x001E, name: "SetCoefficient", run: Some(Y2r::set_coefficient) },
    Command { id: 0x001F, name: "GetCoefficient", run: Some(Y2r::get_coefficient) },
    Command { id: 0x0020, name: "SetStandardCoefficient", run: Some(Y2r::set_standard_coefficient) },
    Command { id: 0x0021, name: "GetStandardCoefficient", run: Some(Y2r::get_standard_coefficient) },
    Command { id: 0x0022, name: "SetAlpha", run: Some(Y2r::set_alpha) },
    Command { id: 0x0023, name: "GetAlpha", run: Some(Y2r::get_alpha) },
    Command { id: 0x0024, name: "SetDitheringWeightParams", run: Some(Y2r::set_dithering_weight_params) },
    Command { id: 0x0025, name: "GetDitheringWeightParams", run: Some(Y2r::get_dithering_weight_params) },
    Command { id: 0x0026, name: "StartConversion", run: Some(Y2r::start_conversion) },
    Command { id: 0x0027, name: "StopConversion", run: Some(Y2r::stop_conversion) },
    Command { id: 0x0028, name: "IsBusyConversion", run: Some(Y2r::is_busy_conversion) },
    Command { id: 0x0029, name: "SetPackageParameter", run: Some(Y2r::set_package_parameter) },
    Command { id: 0x002A, name: "PingProcess", run: Some(Y2r::ping_process) },
    Command { id: 0x002B, name: "DriverInitialize", run: Some(Y2r::driver_initialize) },
    Command { id: 0x002C, name: "DriverFinalize", run: Some(Y2r::driver_finalize) },
    Command { id: 0x002D, name: "GetPackageParameter", run: Some(Y2r::get_package_parameter) },
];

// Handlers of the tables above.
impl Y2r {
    fn set_input_format(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        choose(&mut self.config.input_format, r.args().raw()?);
        r.reply_ok();
        Ok(())
    }
    fn get_input_format(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).raw(self.config.input_format as u32);
        Ok(())
    }
    fn set_output_format(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        choose(&mut self.config.output_format, r.args().raw()?);
        r.reply_ok();
        Ok(())
    }
    fn get_output_format(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).raw(self.config.output_format as u32);
        Ok(())
    }
    fn set_rotation(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        choose(&mut self.config.rotation, r.args().raw()?);
        r.reply_ok();
        Ok(())
    }
    fn get_rotation(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).raw(self.config.rotation as u32);
        Ok(())
    }
    fn set_block_alignment(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        choose(&mut self.config.alignment, r.args().raw()?);
        r.reply_ok();
        Ok(())
    }
    fn get_block_alignment(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).raw(self.config.alignment as u32);
        Ok(())
    }
    fn set_spacial_dithering(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.spacial_dithering = r.args().flag()?;
        r.reply_ok();
        Ok(())
    }
    fn get_spacial_dithering(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).flag(self.spacial_dithering);
        Ok(())
    }
    fn set_temporal_dithering(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.temporal_dithering = r.args().flag()?;
        r.reply_ok();
        Ok(())
    }
    fn get_temporal_dithering(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).flag(self.temporal_dithering);
        Ok(())
    }
    fn set_transfer_end_interrupt(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.transfer_end_interrupt = r.args().flag()?;
        r.reply_ok();
        Ok(())
    }
    fn get_transfer_end_interrupt(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).flag(self.transfer_end_interrupt);
        Ok(())
    }
    fn get_transfer_end_event(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 1, 2).copy_object(&self.completed);
        Ok(())
    }
    fn set_sending_y(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.config.source_y = buffer(r)?;
        r.reply_ok();
        Ok(())
    }
    fn set_sending_u(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.config.source_u = buffer(r)?;
        r.reply_ok();
        Ok(())
    }
    fn set_sending_v(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.config.source_v = buffer(r)?;
        r.reply_ok();
        Ok(())
    }
    fn set_sending_yuyv(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.config.source_yuyv = buffer(r)?;
        r.reply_ok();
        Ok(())
    }
    fn set_receiving(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.config.destination = buffer(r)?;
        r.reply_ok();
        Ok(())
    }
    fn is_finished_sending_yuv(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).flag(true);
        Ok(())
    }
    fn is_finished_sending_y(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).flag(true);
        Ok(())
    }
    fn is_finished_sending_u(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).flag(true);
        Ok(())
    }
    fn is_finished_sending_v(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).flag(true);
        Ok(())
    }
    fn is_finished_receiving(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).flag(true);
        Ok(())
    }
    fn set_input_line_width(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let width: u32 = r.args().raw()?;
        self.config.set_input_line_width(width as u16)?;
        r.reply_ok();
        Ok(())
    }
    fn get_input_line_width(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).raw(u32::from(self.config.input_line_width));
        Ok(())
    }
    fn set_input_lines(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let lines: u32 = r.args().raw()?;
        self.config.set_input_lines(lines as u16)?;
        r.reply_ok();
        Ok(())
    }
    fn get_input_lines(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).raw(u32::from(self.config.input_lines));
        Ok(())
    }
    fn set_coefficient(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.config.coefficients = r.args().raw()?;
        r.reply_ok();
        Ok(())
    }
    fn get_coefficient(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 5, 0).raw(self.config.coefficients);
        Ok(())
    }
    fn set_standard_coefficient(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.config.set_standard_coefficient(r.args().raw()?)?;
        r.reply_ok();
        Ok(())
    }
    fn get_standard_coefficient(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let index: u32 = r.args().raw()?;
        let coefficients = STANDARD_COEFFICIENTS.get(index as usize).ok_or(INVALID_ENUM)?;
        r.reply(ResultCode::SUCCESS, 5, 0).raw(*coefficients);
        Ok(())
    }
    fn set_alpha(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.config.alpha = r.args().raw::<u32>()? as u16;
        r.reply_ok();
        Ok(())
    }
    fn get_alpha(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).raw(u32::from(self.config.alpha));
        Ok(())
    }
    fn set_dithering_weight_params(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.dithering_weights = r.args().raw()?;
        r.reply_ok();
        Ok(())
    }
    fn get_dithering_weight_params(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 9, 0).raw(self.dithering_weights);
        Ok(())
    }
    fn start_conversion(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let space = m.kernel.get::<Process>(r.process).ok_or(INVALID_HANDLE)?.vm.space.clone();
        // The size of the picture would be the thing, but it leaves out the gaps.
        let to = &self.config.destination;
        let len = u32::from(self.config.input_lines) * (u32::from(to.transfer_unit) + u32::from(to.gap));
        space.flush_gpu(VAddr(to.address), len, true);
        y2r_convert::convert(&space, self.config);

        if self.busy {
            m.timing.unschedule(self.completion, 0);
        }
        m.timing.schedule(CONVERSION_CYCLES, self.completion, 0, None);
        self.busy = true;
        r.reply_ok();
        Ok(())
    }
    fn stop_conversion(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        if std::mem::take(&mut self.busy) {
            m.timing.unschedule(self.completion, 0);
        }
        r.reply_ok();
        Ok(())
    }
    fn is_busy_conversion(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).flag(self.busy);
        Ok(())
    }
    fn set_package_parameter(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let package: Package = r.args().raw()?;
        let config = &mut self.config;
        choose(&mut config.input_format, package.input_format);
        choose(&mut config.output_format, package.output_format);
        choose(&mut config.rotation, package.rotation);
        choose(&mut config.alignment, package.alignment);
        config.set_input_line_width(package.input_line_width)?;
        config.set_input_lines(package.input_lines)?;
        config.set_standard_coefficient(package.standard_coefficient)?;
        config.alpha = package.alpha;
        r.reply_ok();
        Ok(())
    }
    fn ping_process(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).raw(0u32);
        Ok(())
    }
    fn driver_initialize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        // The number of lines and the buffer for YUYV stay, as in the C++.
        let ConversionConfig { input_lines, source_yuyv, .. } = self.config;
        self.config = ConversionConfig { input_lines, source_yuyv, ..ConversionConfig::INITIAL };
        m.kernel.clear(self.completed.id());
        r.reply_ok();
        Ok(())
    }
    fn driver_finalize(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply_ok();
        Ok(())
    }
    fn get_package_parameter(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let config = &self.config;
        let standard = STANDARD_COEFFICIENTS.iter().position(|set| *set == config.coefficients);
        // The C++ writes its own larger structure into these three words.
        let package = Package {
            input_format: config.input_format as u8,
            output_format: config.output_format as u8,
            rotation: config.rotation as u8,
            alignment: config.alignment as u8,
            input_line_width: config.input_line_width,
            input_lines: config.input_lines,
            standard_coefficient: standard.unwrap_or(0) as u8,
            padding: 0,
            alpha: config.alpha,
        };
        r.reply(ResultCode::SUCCESS, 4, 0).raw(package);
        Ok(())
    }
}

/// The process that comes last owns the buffer. As in the C++, it is taken to be the one that asks.
fn buffer(r: &mut Request) -> KResult<ConversionBuffer> {
    let mut args = r.args();
    let [address, image_size, transfer_unit, gap]: [u32; 4] = args.raw()?;
    args.object()?;
    Ok(ConversionBuffer { address, image_size, transfer_unit: transfer_unit as u16, gap: gap as u16 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::testing::Rig;
    use cal3ds_api::StateMode;
    use cal3ds_kernel::ipc::{COMMAND_WORDS, copy_handles, header};
    use cal3ds_kernel::objects::Event;

    struct Console {
        rig: Rig,
        session: KRef,
        process: u32,
    }
    impl Console {
        fn new() -> Self {
            let mut rig = Rig::new();
            cal3ds_kernel::framework::install::<Y2r>(&mut rig.m);
            let session = rig.connect("y2r:u").unwrap();
            let me = rig.m.kernel.strong(rig.process).unwrap();
            let process = rig.give(&me);
            Self { rig, session, process }
        }
        fn call(&mut self, id: u16, args: &[u32]) -> [u32; COMMAND_WORDS] {
            self.rig.call(&self.session, &[&[header(id, args.len() as u32, 0)], args].concat())
        }
        fn set(&mut self, id: u16, args: &[u32]) {
            assert_eq!(self.call(id, args)[..2], [header(id, 1, 0), 0]);
        }
        fn refuses(&mut self, id: u16, args: &[u32], code: ResultCode) {
            assert_eq!(self.call(id, args)[..2], [header(id, 1, 0), code.0]);
        }
        fn get(&mut self, id: u16) -> u32 {
            let reply = self.call(id, &[]);
            assert_eq!(reply[..2], [header(id, 2, 0), 0]);
            reply[2]
        }
        fn plane(&mut self, id: u16, from: u32, size: u32, unit: u32) {
            let at = self.rig.memory().0 + from;
            let command = [header(id, 4, 2), at, size, unit, 0, copy_handles(1), self.process];
            assert_eq!(self.rig.call(&self.session, &command)[..2], [header(id, 1, 0), 0]);
        }
        /// A picture of 8 by 8 in planes, whose luma counts up, to RGB565 at 0x200.
        fn picture(&mut self, rotation: u32) {
            let luma: [u8; 64] = std::array::from_fn(|i| i as u8 * 4);
            self.rig.space().write_block(self.rig.memory(), &luma);
            self.rig.space().write_block(self.rig.memory().offset(64), &[0x80; 64]);
            self.set(0x2B, &[]);
            self.set(0x29, &[0x0000_0300 | rotation << 16, 8 | 8 << 16, 0]);
            self.plane(0x10, 0, 64, 8);
            self.plane(0x11, 64, 32, 4);
            self.plane(0x12, 96, 32, 4);
            self.plane(0x18, 0x200, 128, 16);
        }
        fn result(&self) -> [u16; 64] {
            self.rig.space().read(self.rig.memory().offset(0x200))
        }
        fn signalled(&mut self) -> bool {
            let event = self.rig.m.with::<Y2r, _>(|y2r, _| y2r.completed.id()).unwrap();
            self.rig.m.kernel.get::<Event>(event).unwrap().signalled
        }
    }

    #[test]
    fn converts_a_picture_and_tells_when_it_is_ready() {
        let mut console = Console::new();
        console.picture(0);
        console.set(0x26, &[]);
        assert_eq!((console.get(0x28), console.signalled()), (1, false));
        // 50,000 cycles are 186 microseconds, and each command takes 40.
        console.rig.reply_after(90_000);
        assert_eq!(console.get(0x28), 1);
        console.rig.reply_after(40_000);
        assert_eq!((console.get(0x28), console.signalled()), (0, true));

        let picture = console.result();
        let parts = picture.map(|pixel| [pixel >> 11, pixel >> 6 & 0x1F, pixel & 0x1F]);
        for (at, [red, green, blue]) in parts.into_iter().enumerate() {
            let grey = at as u16 / 2;
            assert!(red.abs_diff(grey) <= 1 && green.abs_diff(grey) <= 1 && blue.abs_diff(grey) <= 1, "{picture:04X?}");
        }
    }

    #[test]
    fn turns_a_picture() {
        let mut console = Console::new();
        console.picture(0);
        console.set(0x26, &[]);
        let straight = console.result();
        let at = |x: usize, y: usize| straight[y * 8 + x];
        for (rotation, from) in [
            (1, (|x, y| (y, 7 - x)) as fn(usize, usize) -> (usize, usize)),
            (2, |x, y| (7 - x, 7 - y)),
            (3, |x, y| (7 - y, x)),
        ] {
            console.picture(rotation);
            assert_eq!(console.get(0x06), rotation);
            console.set(0x26, &[]);
            let want: [u16; 64] = std::array::from_fn(|i| {
                let (x, y) = from(i % 8, i / 8);
                at(x, y)
            });
            assert_eq!(console.result(), want, "{rotation}");
        }
    }

    #[test]
    fn a_conversion_that_is_stopped_or_started_anew() {
        let mut console = Console::new();
        console.picture(0);
        console.set(0x26, &[]);
        console.set(0x27, &[]);
        assert_eq!(console.get(0x28), 0);
        console.rig.reply_after(1_000_000);
        assert!(!console.signalled());

        // The second one counts its time from its own start, and there is one event.
        console.set(0x26, &[]);
        console.rig.reply_after(100_000);
        console.set(0x26, &[]);
        console.rig.reply_after(50_000);
        assert_eq!(console.get(0x28), 1);
        console.rig.reply_after(100_000);
        assert_eq!((console.get(0x28), console.signalled()), (0, true));
        let next = console.rig.m.with::<Y2r, _>(|y2r, m| m.timing.time_left(y2r.completion, 0)).unwrap();
        assert_eq!(next, None);
        // `DriverInitialize` takes the signal back.
        console.set(0x2B, &[]);
        assert!(!console.signalled());
    }

    #[test]
    fn values_that_the_console_refuses() {
        let mut console = Console::new();
        console.set(0x1A, &[1024]);
        console.set(0x1C, &[100]);
        for width in [0, 12, 1032, 0xFFFF] {
            console.refuses(0x1A, &[width], OUT_OF_RANGE);
        }
        for lines in [0, 1025] {
            console.refuses(0x1C, &[lines], OUT_OF_RANGE);
        }
        assert_eq!((console.get(0x1B), console.get(0x1D)), (1024, 100));
        // Taken, but without effect.
        console.set(0x1C, &[1024]);
        assert_eq!(console.get(0x1D), 100);

        console.refuses(0x20, &[4], INVALID_ENUM);
        console.refuses(0x21, &[4], INVALID_ENUM);
        // The setter takes a byte, the getter the whole word.
        console.refuses(0x21, &[0x100], INVALID_ENUM);
        console.set(0x20, &[0x101]);
        assert_eq!(console.call(0x1F, &[])[2], 0x0193_0100);
        console.set(0x20, &[3]);
        let coefficients = console.call(0x1F, &[]);
        assert_eq!(coefficients[..6], [header(0x1F, 5, 0), 0, 0x01CA_012A, 0x0036_0088, 0xE0FC_021C, 0xDBDF_099C]);
        assert_eq!(console.call(0x21, &[3])[2..6], coefficients[2..6]);

        // A package takes effect up to what is wrong with it.
        console.refuses(0x29, &[0x0102_0104, 7 | 8 << 16, 0], OUT_OF_RANGE);
        assert_eq!([2, 4, 6, 8, 0x1B].map(|id| console.get(id)), [4, 1, 2, 1, 1024]);
        console.refuses(0x29, &[0, 16 | 8 << 16, 0x0055_0009], INVALID_ENUM);
        assert_eq!([0x1B, 0x1D, 0x23].map(|id| console.get(id)), [16, 8, 0]);
        console.set(0x29, &[0x0001_0203, 24 | 32 << 16, 0x0055_0002]);
        assert_eq!(console.call(0x2D, &[])[..5], [header(0x2D, 4, 0), 0, 0x0001_0203, 24 | 32 << 16, 0x0055_0002]);
    }

    #[test]
    fn what_the_driver_starts_with_and_what_a_state_holds() {
        let mut console = Console::new();
        let weights: [u32; 8] = std::array::from_fn(|i| (2 * i as u32 + 1) << 16 | 2 * i as u32);
        console.set(0x24, &weights);
        for id in [0x09, 0x0B, 0x0D] {
            console.set(id, &[1]);
        }
        console.picture(1);
        console.set(0x22, &[0x7F]);
        console.set(0x26, &[]);
        // `DriverFinalize` changes nothing.
        console.set(0x2C, &[]);
        let mut state = Vec::new();
        let mut w = StateWriter::new(&mut state, StateMode::RunAhead);
        console.rig.m.kernel.save(&mut w);
        console.rig.m.timing.save(&mut w);
        console.rig.m.with::<Y2r, _>(|y2r, _| y2r.save(&mut w));

        console.set(0x2B, &[]);
        assert_eq!([2, 4, 6, 8, 0x1B, 0x1D, 0x23].map(|id| console.get(id)), [0, 0, 0, 0, 1024, 8, 0]);
        assert_eq!(console.call(0x1F, &[])[2..6], [0; 4]);
        console.rig.reply_after(1_000_000);
        assert_eq!(console.get(0x28), 0);

        let mut r = StateReader::new(&state, StateMode::RunAhead);
        console.rig.m.kernel.load(&mut r).unwrap();
        console.rig.m.timing.load(&mut r).unwrap();
        console.rig.m.with::<Y2r, _>(|y2r, _| y2r.load(&mut r).unwrap());
        // First of all, or the conversion is over by then.
        assert_eq!([0x28, 4, 6, 0x1B, 0x23].map(|id| console.get(id)), [1, 3, 1, 8, 0x7F]);
        assert_eq!([0x0A, 0x0C, 0x0E].map(|id| console.get(id)), [1; 3]);
        assert_eq!(console.call(0x25, &[])[2..10], weights);
        console.rig.reply_after(1_000_000);
        assert_eq!((console.get(0x28), console.signalled()), (0, true));
    }
}
