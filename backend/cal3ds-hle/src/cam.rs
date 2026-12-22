// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-a-cam-y2r`: CAM cameras and the Y2R service.
//!
//! `cam:u`, `cam:s`, `cam:c` and `cam:q`: the three cameras.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, RunAheadPolicy};
use cal3ds_kernel::ipc::Request;

/// `cam_params.h`, as the guest numbers them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Flip {
    None,
    Horizontal,
    Vertical,
    Reverse,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Effect {
    None,
    Mono,
    Sepia,
    Negative,
    Negafilm,
    Sepia01,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum OutputFormat {
    Yuv422,
    Rgb565,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum FrameRate {
    Rate15,
    Rate15To5,
    Rate15To2,
    Rate10,
    Rate8_5,
    Rate5,
    Rate20,
    Rate20To5,
    Rate30,
    Rate30To5,
    Rate15To10,
    Rate20To10,
    Rate30To10,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Resolution {
    pub width: u16,
    pub height: u16,
    pub crop_from: (u16, u16),
    pub crop_to: (u16, u16),
}

pub struct Cam {
    _private: (),
}
impl Module for Cam {
    const NAME: &'static str = "CAM";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "cam:u", kind: PortKind::Service, max_sessions: 1, commands: CAM_U },
        Port { name: "cam:s", kind: PortKind::Service, max_sessions: 1, commands: CAM_S },
        Port { name: "cam:c", kind: PortKind::Service, max_sessions: 1, commands: CAM_C },
        Port { name: "cam:q", kind: PortKind::Service, max_sessions: 1, commands: &[] },
    ];
    const RUN_AHEAD: RunAheadPolicy = RunAheadPolicy { always_active: false, keeps_host_state: true };

    fn create(m: &mut Machine) -> Self {
        // A title that finds the service, and does not use it, runs. Nothing is there to be saved yet.
        Self { _private: () }
    }
}
impl State for Cam {
    fn save(&self, w: &mut StateWriter<'_>) {}
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        Ok(())
    }
}
impl Cam {
    /// The settings name another camera.
    pub fn reload(&mut self, m: &mut Machine) {
        // No command that opens a camera is there yet.
    }
}

static CAM_U: &[Command<Cam>] = &[
    Command { id: 0x0001, name: "StartCapture", run: Some(Cam::start_capture) },
    Command { id: 0x0002, name: "StopCapture", run: Some(Cam::stop_capture) },
    Command { id: 0x0003, name: "IsBusy", run: Some(Cam::is_busy) },
    Command { id: 0x0004, name: "ClearBuffer", run: Some(Cam::clear_buffer) },
    Command { id: 0x0005, name: "GetVsyncInterruptEvent", run: Some(Cam::get_vsync_interrupt_event) },
    Command { id: 0x0006, name: "GetBufferErrorInterruptEvent", run: Some(Cam::get_buffer_error_interrupt_event) },
    Command { id: 0x0007, name: "SetReceiving", run: Some(Cam::set_receiving) },
    Command { id: 0x0008, name: "IsFinishedReceiving", run: Some(Cam::is_finished_receiving) },
    Command { id: 0x0009, name: "SetTransferLines", run: Some(Cam::set_transfer_lines) },
    Command { id: 0x000A, name: "GetMaxLines", run: Some(Cam::get_max_lines) },
    Command { id: 0x000B, name: "SetTransferBytes", run: Some(Cam::set_transfer_bytes) },
    Command { id: 0x000C, name: "GetTransferBytes", run: Some(Cam::get_transfer_bytes) },
    Command { id: 0x000D, name: "GetMaxBytes", run: Some(Cam::get_max_bytes) },
    Command { id: 0x000E, name: "SetTrimming", run: Some(Cam::set_trimming) },
    Command { id: 0x000F, name: "IsTrimming", run: Some(Cam::is_trimming) },
    Command { id: 0x0010, name: "SetTrimmingParams", run: Some(Cam::set_trimming_params) },
    Command { id: 0x0011, name: "GetTrimmingParams", run: Some(Cam::get_trimming_params) },
    Command { id: 0x0012, name: "SetTrimmingParamsCenter", run: Some(Cam::set_trimming_params_center) },
    Command { id: 0x0013, name: "Activate", run: Some(Cam::activate) },
    Command { id: 0x0014, name: "SwitchContext", run: Some(Cam::switch_context) },
    Command { id: 0x0015, name: "SetExposure", run: None },
    Command { id: 0x0016, name: "SetWhiteBalance", run: None },
    Command { id: 0x0017, name: "SetWhiteBalanceWithoutBaseUp", run: None },
    Command { id: 0x0018, name: "SetSharpness", run: None },
    Command { id: 0x0019, name: "SetAutoExposure", run: None },
    Command { id: 0x001A, name: "IsAutoExposure", run: None },
    Command { id: 0x001B, name: "SetAutoWhiteBalance", run: None },
    Command { id: 0x001C, name: "IsAutoWhiteBalance", run: None },
    Command { id: 0x001D, name: "FlipImage", run: Some(Cam::flip_image) },
    Command { id: 0x001E, name: "SetDetailSize", run: Some(Cam::set_detail_size) },
    Command { id: 0x001F, name: "SetSize", run: Some(Cam::set_size) },
    Command { id: 0x0020, name: "SetFrameRate", run: Some(Cam::set_frame_rate) },
    Command { id: 0x0021, name: "SetPhotoMode", run: None },
    Command { id: 0x0022, name: "SetEffect", run: Some(Cam::set_effect) },
    Command { id: 0x0023, name: "SetContrast", run: None },
    Command { id: 0x0024, name: "SetLensCorrection", run: None },
    Command { id: 0x0025, name: "SetOutputFormat", run: Some(Cam::set_output_format) },
    Command { id: 0x0026, name: "SetAutoExposureWindow", run: None },
    Command { id: 0x0027, name: "SetAutoWhiteBalanceWindow", run: None },
    Command { id: 0x0028, name: "SetNoiseFilter", run: None },
    Command { id: 0x0029, name: "SynchronizeVsyncTiming", run: Some(Cam::synchronize_vsync_timing) },
    Command { id: 0x002A, name: "GetLatestVsyncTiming", run: Some(Cam::get_latest_vsync_timing) },
    Command { id: 0x002B, name: "GetStereoCameraCalibrationData", run: Some(Cam::get_stereo_camera_calibration_data) },
    Command { id: 0x002C, name: "SetStereoCameraCalibrationData", run: None },
    Command { id: 0x002D, name: "WriteRegisterI2c", run: None },
    Command { id: 0x002E, name: "WriteMcuVariableI2c", run: None },
    Command { id: 0x002F, name: "ReadRegisterI2cExclusive", run: None },
    Command { id: 0x0030, name: "ReadMcuVariableI2cExclusive", run: None },
    Command { id: 0x0031, name: "SetImageQualityCalibrationData", run: None },
    Command { id: 0x0032, name: "GetImageQualityCalibrationData", run: None },
    Command {
        id: 0x0033,
        name: "SetPackageParameterWithoutContext",
        run: Some(Cam::set_package_parameter_without_context),
    },
    Command { id: 0x0034, name: "SetPackageParameterWithContext", run: Some(Cam::set_package_parameter_with_context) },
    Command {
        id: 0x0035,
        name: "SetPackageParameterWithContextDetail",
        run: Some(Cam::set_package_parameter_with_context_detail),
    },
    Command {
        id: 0x0036,
        name: "GetSuitableY2rStandardCoefficient",
        run: Some(Cam::get_suitable_y2r_standard_coefficient),
    },
    Command { id: 0x0037, name: "PlayShutterSoundWithWave", run: None },
    Command { id: 0x0038, name: "PlayShutterSound", run: Some(Cam::play_shutter_sound) },
    Command { id: 0x0039, name: "DriverInitialize", run: Some(Cam::driver_initialize) },
    Command { id: 0x003A, name: "DriverFinalize", run: Some(Cam::driver_finalize) },
    Command { id: 0x003B, name: "GetActivatedCamera", run: None },
    Command { id: 0x003C, name: "GetSleepCamera", run: None },
    Command { id: 0x003D, name: "SetSleepCamera", run: None },
    Command { id: 0x003E, name: "SetBrightnessSynchronization", run: None },
];

static CAM_S: &[Command<Cam>] = &[
    Command { id: 0x0001, name: "StartCapture", run: Some(Cam::start_capture) },
    Command { id: 0x0002, name: "StopCapture", run: Some(Cam::stop_capture) },
    Command { id: 0x0003, name: "IsBusy", run: Some(Cam::is_busy) },
    Command { id: 0x0004, name: "ClearBuffer", run: Some(Cam::clear_buffer) },
    Command { id: 0x0005, name: "GetVsyncInterruptEvent", run: Some(Cam::get_vsync_interrupt_event) },
    Command { id: 0x0006, name: "GetBufferErrorInterruptEvent", run: Some(Cam::get_buffer_error_interrupt_event) },
    Command { id: 0x0007, name: "SetReceiving", run: Some(Cam::set_receiving) },
    Command { id: 0x0008, name: "IsFinishedReceiving", run: Some(Cam::is_finished_receiving) },
    Command { id: 0x0009, name: "SetTransferLines", run: Some(Cam::set_transfer_lines) },
    Command { id: 0x000A, name: "GetMaxLines", run: Some(Cam::get_max_lines) },
    Command { id: 0x000B, name: "SetTransferBytes", run: Some(Cam::set_transfer_bytes) },
    Command { id: 0x000C, name: "GetTransferBytes", run: Some(Cam::get_transfer_bytes) },
    Command { id: 0x000D, name: "GetMaxBytes", run: Some(Cam::get_max_bytes) },
    Command { id: 0x000E, name: "SetTrimming", run: Some(Cam::set_trimming) },
    Command { id: 0x000F, name: "IsTrimming", run: Some(Cam::is_trimming) },
    Command { id: 0x0010, name: "SetTrimmingParams", run: Some(Cam::set_trimming_params) },
    Command { id: 0x0011, name: "GetTrimmingParams", run: Some(Cam::get_trimming_params) },
    Command { id: 0x0012, name: "SetTrimmingParamsCenter", run: Some(Cam::set_trimming_params_center) },
    Command { id: 0x0013, name: "Activate", run: Some(Cam::activate) },
    Command { id: 0x0014, name: "SwitchContext", run: Some(Cam::switch_context) },
    Command { id: 0x0015, name: "SetExposure", run: None },
    Command { id: 0x0016, name: "SetWhiteBalance", run: None },
    Command { id: 0x0017, name: "SetWhiteBalanceWithoutBaseUp", run: None },
    Command { id: 0x0018, name: "SetSharpness", run: None },
    Command { id: 0x0019, name: "SetAutoExposure", run: None },
    Command { id: 0x001A, name: "IsAutoExposure", run: None },
    Command { id: 0x001B, name: "SetAutoWhiteBalance", run: None },
    Command { id: 0x001C, name: "IsAutoWhiteBalance", run: None },
    Command { id: 0x001D, name: "FlipImage", run: Some(Cam::flip_image) },
    Command { id: 0x001E, name: "SetDetailSize", run: Some(Cam::set_detail_size) },
    Command { id: 0x001F, name: "SetSize", run: Some(Cam::set_size) },
    Command { id: 0x0020, name: "SetFrameRate", run: Some(Cam::set_frame_rate) },
    Command { id: 0x0021, name: "SetPhotoMode", run: None },
    Command { id: 0x0022, name: "SetEffect", run: Some(Cam::set_effect) },
    Command { id: 0x0023, name: "SetContrast", run: None },
    Command { id: 0x0024, name: "SetLensCorrection", run: None },
    Command { id: 0x0025, name: "SetOutputFormat", run: Some(Cam::set_output_format) },
    Command { id: 0x0026, name: "SetAutoExposureWindow", run: None },
    Command { id: 0x0027, name: "SetAutoWhiteBalanceWindow", run: None },
    Command { id: 0x0028, name: "SetNoiseFilter", run: None },
    Command { id: 0x0029, name: "SynchronizeVsyncTiming", run: Some(Cam::synchronize_vsync_timing) },
    Command { id: 0x002A, name: "GetLatestVsyncTiming", run: Some(Cam::get_latest_vsync_timing) },
    Command { id: 0x002B, name: "GetStereoCameraCalibrationData", run: Some(Cam::get_stereo_camera_calibration_data) },
    Command { id: 0x002C, name: "SetStereoCameraCalibrationData", run: None },
    Command { id: 0x002D, name: "WriteRegisterI2c", run: None },
    Command { id: 0x002E, name: "WriteMcuVariableI2c", run: None },
    Command { id: 0x002F, name: "ReadRegisterI2cExclusive", run: None },
    Command { id: 0x0030, name: "ReadMcuVariableI2cExclusive", run: None },
    Command { id: 0x0031, name: "SetImageQualityCalibrationData", run: None },
    Command { id: 0x0032, name: "GetImageQualityCalibrationData", run: None },
    Command {
        id: 0x0033,
        name: "SetPackageParameterWithoutContext",
        run: Some(Cam::set_package_parameter_without_context),
    },
    Command { id: 0x0034, name: "SetPackageParameterWithContext", run: Some(Cam::set_package_parameter_with_context) },
    Command {
        id: 0x0035,
        name: "SetPackageParameterWithContextDetail",
        run: Some(Cam::set_package_parameter_with_context_detail),
    },
    Command {
        id: 0x0036,
        name: "GetSuitableY2rStandardCoefficient",
        run: Some(Cam::get_suitable_y2r_standard_coefficient),
    },
    Command { id: 0x0037, name: "PlayShutterSoundWithWave", run: None },
    Command { id: 0x0038, name: "PlayShutterSound", run: Some(Cam::play_shutter_sound) },
    Command { id: 0x0039, name: "DriverInitialize", run: Some(Cam::driver_initialize) },
    Command { id: 0x003A, name: "DriverFinalize", run: Some(Cam::driver_finalize) },
    Command { id: 0x003B, name: "GetActivatedCamera", run: None },
    Command { id: 0x003C, name: "GetSleepCamera", run: None },
    Command { id: 0x003D, name: "SetSleepCamera", run: None },
    Command { id: 0x003E, name: "SetBrightnessSynchronization", run: None },
];

static CAM_C: &[Command<Cam>] = &[
    Command { id: 0x0001, name: "StartCapture", run: Some(Cam::start_capture) },
    Command { id: 0x0002, name: "StopCapture", run: Some(Cam::stop_capture) },
    Command { id: 0x0003, name: "IsBusy", run: Some(Cam::is_busy) },
    Command { id: 0x0004, name: "ClearBuffer", run: Some(Cam::clear_buffer) },
    Command { id: 0x0005, name: "GetVsyncInterruptEvent", run: Some(Cam::get_vsync_interrupt_event) },
    Command { id: 0x0006, name: "GetBufferErrorInterruptEvent", run: Some(Cam::get_buffer_error_interrupt_event) },
    Command { id: 0x0007, name: "SetReceiving", run: Some(Cam::set_receiving) },
    Command { id: 0x0008, name: "IsFinishedReceiving", run: Some(Cam::is_finished_receiving) },
    Command { id: 0x0009, name: "SetTransferLines", run: Some(Cam::set_transfer_lines) },
    Command { id: 0x000A, name: "GetMaxLines", run: Some(Cam::get_max_lines) },
    Command { id: 0x000B, name: "SetTransferBytes", run: Some(Cam::set_transfer_bytes) },
    Command { id: 0x000C, name: "GetTransferBytes", run: Some(Cam::get_transfer_bytes) },
    Command { id: 0x000D, name: "GetMaxBytes", run: Some(Cam::get_max_bytes) },
    Command { id: 0x000E, name: "SetTrimming", run: Some(Cam::set_trimming) },
    Command { id: 0x000F, name: "IsTrimming", run: Some(Cam::is_trimming) },
    Command { id: 0x0010, name: "SetTrimmingParams", run: Some(Cam::set_trimming_params) },
    Command { id: 0x0011, name: "GetTrimmingParams", run: Some(Cam::get_trimming_params) },
    Command { id: 0x0012, name: "SetTrimmingParamsCenter", run: Some(Cam::set_trimming_params_center) },
    Command { id: 0x0013, name: "Activate", run: Some(Cam::activate) },
    Command { id: 0x0014, name: "SwitchContext", run: Some(Cam::switch_context) },
    Command { id: 0x0015, name: "SetExposure", run: None },
    Command { id: 0x0016, name: "SetWhiteBalance", run: None },
    Command { id: 0x0017, name: "SetWhiteBalanceWithoutBaseUp", run: None },
    Command { id: 0x0018, name: "SetSharpness", run: None },
    Command { id: 0x0019, name: "SetAutoExposure", run: None },
    Command { id: 0x001A, name: "IsAutoExposure", run: None },
    Command { id: 0x001B, name: "SetAutoWhiteBalance", run: None },
    Command { id: 0x001C, name: "IsAutoWhiteBalance", run: None },
    Command { id: 0x001D, name: "FlipImage", run: Some(Cam::flip_image) },
    Command { id: 0x001E, name: "SetDetailSize", run: Some(Cam::set_detail_size) },
    Command { id: 0x001F, name: "SetSize", run: Some(Cam::set_size) },
    Command { id: 0x0020, name: "SetFrameRate", run: Some(Cam::set_frame_rate) },
    Command { id: 0x0021, name: "SetPhotoMode", run: None },
    Command { id: 0x0022, name: "SetEffect", run: Some(Cam::set_effect) },
    Command { id: 0x0023, name: "SetContrast", run: None },
    Command { id: 0x0024, name: "SetLensCorrection", run: None },
    Command { id: 0x0025, name: "SetOutputFormat", run: Some(Cam::set_output_format) },
    Command { id: 0x0026, name: "SetAutoExposureWindow", run: None },
    Command { id: 0x0027, name: "SetAutoWhiteBalanceWindow", run: None },
    Command { id: 0x0028, name: "SetNoiseFilter", run: None },
    Command { id: 0x0029, name: "SynchronizeVsyncTiming", run: Some(Cam::synchronize_vsync_timing) },
    Command { id: 0x002A, name: "GetLatestVsyncTiming", run: Some(Cam::get_latest_vsync_timing) },
    Command { id: 0x002B, name: "GetStereoCameraCalibrationData", run: Some(Cam::get_stereo_camera_calibration_data) },
    Command { id: 0x002C, name: "SetStereoCameraCalibrationData", run: None },
    Command { id: 0x002D, name: "WriteRegisterI2c", run: None },
    Command { id: 0x002E, name: "WriteMcuVariableI2c", run: None },
    Command { id: 0x002F, name: "ReadRegisterI2cExclusive", run: None },
    Command { id: 0x0030, name: "ReadMcuVariableI2cExclusive", run: None },
    Command { id: 0x0031, name: "SetImageQualityCalibrationData", run: None },
    Command { id: 0x0032, name: "GetImageQualityCalibrationData", run: None },
    Command {
        id: 0x0033,
        name: "SetPackageParameterWithoutContext",
        run: Some(Cam::set_package_parameter_without_context),
    },
    Command { id: 0x0034, name: "SetPackageParameterWithContext", run: Some(Cam::set_package_parameter_with_context) },
    Command {
        id: 0x0035,
        name: "SetPackageParameterWithContextDetail",
        run: Some(Cam::set_package_parameter_with_context_detail),
    },
    Command {
        id: 0x0036,
        name: "GetSuitableY2rStandardCoefficient",
        run: Some(Cam::get_suitable_y2r_standard_coefficient),
    },
    Command { id: 0x0037, name: "PlayShutterSoundWithWave", run: None },
    Command { id: 0x0038, name: "PlayShutterSound", run: Some(Cam::play_shutter_sound) },
    Command { id: 0x0039, name: "DriverInitialize", run: Some(Cam::driver_initialize) },
    Command { id: 0x003A, name: "DriverFinalize", run: Some(Cam::driver_finalize) },
    Command { id: 0x003B, name: "GetActivatedCamera", run: None },
    Command { id: 0x003C, name: "GetSleepCamera", run: None },
    Command { id: 0x003D, name: "SetSleepCamera", run: None },
    Command { id: 0x003E, name: "SetBrightnessSynchronization", run: None },
];

// Handlers of the tables above.
impl Cam {
    fn start_capture(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn stop_capture(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn is_busy(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn clear_buffer(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn get_vsync_interrupt_event(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn get_buffer_error_interrupt_event(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_receiving(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn is_finished_receiving(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_transfer_lines(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn get_max_lines(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_transfer_bytes(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn get_transfer_bytes(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn get_max_bytes(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_trimming(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn is_trimming(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_trimming_params(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn get_trimming_params(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_trimming_params_center(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn activate(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn switch_context(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn flip_image(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_detail_size(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_size(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_frame_rate(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_effect(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_output_format(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn synchronize_vsync_timing(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn get_latest_vsync_timing(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn get_stereo_camera_calibration_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_package_parameter_without_context(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_package_parameter_with_context(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn set_package_parameter_with_context_detail(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn get_suitable_y2r_standard_coefficient(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn play_shutter_sound(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn driver_initialize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
    fn driver_finalize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cam-y2r")
    }
}
