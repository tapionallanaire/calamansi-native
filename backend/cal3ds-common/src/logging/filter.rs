// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-logging-diagnostics`: log classes, levels and the filter string.

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Trace,
    Debug,
    Info,
    Warning,
    Error,
    /// The `log` crate has none: see [`log_critical!`](crate::log_critical).
    Critical,
}

impl Level {
    const ALL: [Self; 6] = [Self::Trace, Self::Debug, Self::Info, Self::Warning, Self::Error, Self::Critical];

    pub fn name(self) -> &'static str {
        match self {
            Self::Trace => "Trace",
            Self::Debug => "Debug",
            Self::Info => "Info",
            Self::Warning => "Warning",
            Self::Error => "Error",
            Self::Critical => "Critical",
        }
    }
}

impl From<log::Level> for Level {
    fn from(level: log::Level) -> Self {
        match level {
            log::Level::Trace => Self::Trace,
            log::Level::Debug => Self::Debug,
            log::Level::Info => Self::Info,
            log::Level::Warn => Self::Warning,
            log::Level::Error => Self::Error,
        }
    }
}

/// The log targets of the backend, sorted.
#[rustfmt::skip]
pub const CLASSES: [&str; 73] = [
    "Applet", "Applet.SWKBD", "Audio", "Audio.DSP", "Audio.Sink", "Common", "Common.Filesystem", "Common.Memory",
    "Config", "Core", "Core.ARM11", "Core.Cheats", "Core.Timing", "Debug", "Debug.Breakpoint", "Debug.Emulated",
    "Debug.GDBStub", "Debug.GPU", "Frontend", "HW", "HW.AES", "HW.ECC", "HW.GPU", "HW.LCD", "HW.Memory", "HW.RSA",
    "Input", "Kernel", "Kernel.SVC", "Loader", "Log", "Movie", "Network", "RPC_Server", "Render", "Render.OpenGL",
    "Render.Software", "Render.Vulkan", "Savestate", "Service", "Service.AC", "Service.ACT", "Service.AM",
    "Service.APT", "Service.BOSS", "Service.CAM", "Service.CECD", "Service.CFG", "Service.CSND", "Service.DLP",
    "Service.DSP", "Service.ERR", "Service.FRD", "Service.FS", "Service.GSP", "Service.HID", "Service.HTTP",
    "Service.IR", "Service.LDR", "Service.MIC", "Service.NDM", "Service.NEWS", "Service.NFC", "Service.NIM",
    "Service.NS", "Service.NWM", "Service.PLGLDR", "Service.PS", "Service.PTM", "Service.SOC", "Service.SRV",
    "Service.Y2R", "WebService",
];

/// The lowest level of each class that is logged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Filter {
    classes: [Level; CLASSES.len()],
    /// Targets that are no class: other crates, which log under the path of their module.
    other: Level,
}

impl Default for Filter {
    fn default() -> Self {
        Self::all(Level::Info)
    }
}

impl Filter {
    pub fn all(level: Level) -> Self {
        Self { classes: [level; CLASSES.len()], other: level }
    }

    /// Applies rules such as `*:Info Service:Debug Service.FS:Trace` from left to right. A class does not
    /// include its subclasses. Wrong rules are left out; what is wrong with them is returned.
    #[must_use]
    pub fn parse(&mut self, rules: &str) -> Vec<String> {
        rules.split(' ').filter(|rule| !rule.is_empty()).filter_map(|rule| self.parse_rule(rule).err()).collect()
    }

    fn parse_rule(&mut self, rule: &str) -> Result<(), String> {
        let (class, level) = rule
            .split_once(':')
            .ok_or_else(|| format!("Invalid log filter. Must specify a log level after `:`: {rule}"))?;
        let level = Level::ALL
            .into_iter()
            .find(|l| l.name() == level)
            .ok_or_else(|| format!("Unknown log level in filter: {rule}"))?;
        if class == "*" {
            *self = Self::all(level);
        } else {
            let index = CLASSES.binary_search(&class).map_err(|_| format!("Unknown log class in filter: {rule}"))?;
            self.classes[index] = level;
        }
        Ok(())
    }

    pub fn passes(&self, class: &str, level: Level) -> bool {
        level >= CLASSES.binary_search(&class).map_or(self.other, |index| self.classes[index])
    }

    /// The lowest level that any class logs.
    pub fn lowest(&self) -> Level {
        self.classes.iter().copied().min().map_or(self.other, |level| level.min(self.other))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(rules: &str) -> (Filter, usize) {
        let mut filter = Filter::default();
        let errors = filter.parse(rules);
        (filter, errors.len())
    }

    #[test]
    fn classes_are_sorted() {
        assert!(CLASSES.is_sorted_by(|a, b| a < b));
    }

    #[test]
    fn rules_apply_from_left_to_right() {
        let (filter, errors) = parsed("  Kernel:Trace *:Warning  Service.FS:Trace Service:Critical ");
        assert_eq!(errors, 0);
        assert!(!filter.passes("Kernel", Level::Info), "reset by the later `*`");
        assert!(filter.passes("Kernel", Level::Warning));
        assert!(filter.passes("Service.FS", Level::Trace));
        assert!(!filter.passes("Service", Level::Error));
        assert!(filter.passes("Service", Level::Critical));
        assert!(filter.passes("Service.AM", Level::Warning), "a class does not include its subclasses");
        assert!(filter.passes("naga::front", Level::Warning) && !filter.passes("naga::front", Level::Info));
        assert_eq!(filter.lowest(), Level::Trace);
    }

    #[test]
    fn wrong_rules_are_left_out() {
        for rule in
            ["Service", "Service:", "Service:info", "service:Info", "Service_FS:Info", ":Info", "**:Info", "*:Info:"]
        {
            assert_eq!(parsed(rule), (Filter::default(), 1), "{rule}");
        }
        let (filter, errors) = parsed("Bad:Info Service.FS:Debug *:Loud");
        assert_eq!(errors, 2);
        assert!(filter.passes("Service.FS", Level::Debug));
    }
}
