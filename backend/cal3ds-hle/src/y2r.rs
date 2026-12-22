// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-a-cam-y2r`: CAM cameras and the Y2R service.
//!
//! `y2r:u`: the picture format converter. The conversion itself is `y2r_convert`.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::Machine;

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

pub struct Y2r {
    _private: (),
}
impl Module for Y2r {
    const NAME: &'static str = "Y2R";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "y2r:u", kind: PortKind::Service, max_sessions: 1, commands: Y2R_U },
    ];

    fn create(m: &mut Machine) -> Self {
        todo!("svc-a-cam-y2r")
    }
}
impl State for Y2r {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-a-cam-y2r")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-a-cam-y2r")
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
    fn set_input_format(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn get_input_format(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_output_format(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn get_output_format(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_rotation(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn get_rotation(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_block_alignment(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn get_block_alignment(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_spacial_dithering(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn get_spacial_dithering(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_temporal_dithering(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn get_temporal_dithering(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_transfer_end_interrupt(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn get_transfer_end_interrupt(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn get_transfer_end_event(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_sending_y(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_sending_u(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_sending_v(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_sending_yuyv(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn is_finished_sending_yuv(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn is_finished_sending_y(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn is_finished_sending_u(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn is_finished_sending_v(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_receiving(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn is_finished_receiving(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_input_line_width(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn get_input_line_width(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_input_lines(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn get_input_lines(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_coefficient(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn get_coefficient(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_standard_coefficient(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn get_standard_coefficient(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_alpha(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn get_alpha(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_dithering_weight_params(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn get_dithering_weight_params(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn start_conversion(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn stop_conversion(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn is_busy_conversion(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_package_parameter(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn ping_process(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn driver_initialize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn driver_finalize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn get_package_parameter(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
}
