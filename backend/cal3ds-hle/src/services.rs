// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-a-framework`: Service framework and module table, plus AC and ACT.
//!
//! The table of system modules, in the order they start, and their start. A module can run from the console's own
//! file instead of from this crate.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{ModuleEntry, install};

use crate::{
    ac, act, am, apt, boss, cam, cecd, cfg, csnd, dlp, dsp, err, frd, fs, gsp, hid, http, ir, ldr, mcu, mic, mvd, ndm,
    news, nfc, nim, ns, nwm, plgldr, pm, ps, ptm, pxi, qtm, sm, soc, ssl, y2r,
};

const fn title(id: u64) -> u64 {
    0x0004_0130_0000_0000 | id
}

macro_rules! modules {
    ($($name:literal $title:expr, $online:literal, [$($module:ty),*];)*) => {
        &[$(ModuleEntry { name: $name, title_id: $title, install: &[$(install::<$module>),*], online_recommended: $online }),*]
    };
}

/// `srv:` is not in the table: it starts first and always.
pub static MODULES: &[ModuleEntry] = modules! {
    "FS" title(0x1102), false, [fs::Fs];
    "PM" title(0x1202), false, [pm::Pm];
    "LDR" title(0x3702), false, [ldr::Ldr];
    "PXI" title(0x1402), false, [pxi::Pxi];
    "ERR" 0x0004_0030_0000_8A02, false, [err::Err];
    "AC" title(0x2402), false, [ac::Ac];
    "ACT" title(0x3802), true, [act::Act];
    "AM" title(0x1502), false, [am::Am];
    "BOSS" title(0x3402), true, [boss::Boss];
    "CAM" title(0x1602), false, [cam::Cam, y2r::Y2r];
    "CECD" title(0x2602), true, [cecd::Cecd];
    "CFG" title(0x1702), false, [cfg::Cfg];
    "DLP" title(0x2802), false, [dlp::Dlp];
    "DSP" title(0x1A02), false, [dsp::Dsp];
    "FRD" title(0x3202), true, [frd::Frd];
    "GSP" title(0x1C02), false, [gsp::Gsp];
    "HID" title(0x1D02), false, [hid::Hid];
    "IR" title(0x3302), false, [ir::Ir];
    "MIC" title(0x2002), false, [mic::Mic];
    "MVD" title(0x2000_4102), false, [mvd::Mvd];
    "NDM" title(0x2B02), false, [ndm::Ndm];
    "NEWS" title(0x3502), false, [news::News];
    "NFC" title(0x4002), false, [nfc::Nfc];
    "NIM" title(0x2C02), true, [nim::Nim];
    "NS" title(0x8002), false, [ns::Ns, apt::Apt];
    "NWM" title(0x2D02), false, [nwm::Nwm];
    "PTM" title(0x2202), false, [ptm::Ptm];
    "QTM" title(0x4202), false, [qtm::Qtm];
    "CSND" title(0x2702), false, [csnd::CsndSnd];
    "HTTP" title(0x2902), false, [http::Http];
    "SOC" title(0x2E02), false, [soc::Soc];
    "SSL" title(0x2F02), false, [ssl::Ssl];
    "PS" title(0x3102), false, [ps::Ps];
    "PLGLDR" title(0x6902), false, [plgldr::Plgldr];
    "MCU" title(0x1F02), false, [mcu::Mcu];
    // Only from the console's own files.
    "CDC" title(0x1802), false, [];
    "GPIO" title(0x1B02), false, [];
    "I2C" title(0x1E02), false, [];
    "MP" title(0x2A02), false, [];
    "PDN" title(0x2102), false, [];
    "SPI" title(0x2302), false, [];
};

/// Titles of the modules that run from the console's own files. They are part of the guest in a state, so a load
/// must not start them again.
#[derive(Clone, Debug, Default)]
pub struct LleModules(pub Vec<u64>);

impl State for LleModules {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-a-framework")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-a-framework")
    }
}

/// Installs `srv:` and every module, for the title `program_id`. `loading` keeps the modules of a state out.
pub fn init(m: &mut Machine, program_id: u64, allow_lle: bool, loading: bool) -> KResult {
    m.ext.insert(LleModules::default());
    install::<sm::Sm>(m);
    todo!("svc-a-framework")
}

/// Calls `Module::loaded` of every module, after a state was read.
pub fn after_state_load(m: &mut Machine) {
    todo!("svc-a-framework")
}

#[cfg(test)]
mod tests {
    use super::*;
    use cal3ds_kernel::framework::{Module, PortKind};
    use std::collections::BTreeSet;

    /// Port names of a module, and a check that no command id is there twice.
    fn ports<M: Module>(names: &mut BTreeSet<&'static str>) {
        for port in M::PORTS {
            assert!(port.kind == PortKind::Session || names.insert(port.name), "{} twice", port.name);
            assert!(port.commands.windows(2).all(|c| c[0].id < c[1].id), "{} is not sorted", port.name);
        }
    }

    #[test]
    fn tables_are_complete() {
        assert_eq!(MODULES.len(), 41);
        assert_eq!(MODULES.iter().map(|m| m.title_id).collect::<BTreeSet<_>>().len(), 41);
        let mut names = BTreeSet::new();
        macro_rules! all { ($($module:ty),*) => { $(ports::<$module>(&mut names);)* }; }
        all!(
            ac::Ac,
            act::Act,
            am::Am,
            apt::Apt,
            boss::Boss,
            cam::Cam,
            cecd::Cecd,
            cfg::Cfg,
            csnd::CsndSnd,
            dlp::Dlp,
            dsp::Dsp,
            err::Err,
            frd::Frd,
            fs::Fs,
            gsp::Gsp,
            hid::Hid,
            http::Http,
            ir::Ir,
            ldr::Ldr,
            mcu::Mcu,
            mic::Mic,
            mvd::Mvd,
            ndm::Ndm,
            news::News,
            nfc::Nfc,
            nim::Nim,
            ns::Ns,
            nwm::Nwm,
            plgldr::Plgldr,
            pm::Pm,
            ps::Ps,
            ptm::Ptm,
            pxi::Pxi,
            qtm::Qtm,
            sm::Sm,
            soc::Soc,
            ssl::Ssl,
            y2r::Y2r
        );
        assert_eq!(names.len(), 82);
    }
}
