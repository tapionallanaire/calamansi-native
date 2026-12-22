//! Which log lines go to logcat, set on a device without a new build:
//! `adb shell setprop debug.calamansi.log debug`, or per part of the code
//! `adb shell setprop debug.calamansi.log warn,zakuro_gpu::pipelines=debug`, before the app starts.

use log::LevelFilter;

#[derive(Debug, PartialEq)]
pub(crate) struct Filter {
    default: LevelFilter,
    /// target prefixes, the longest that fits counts
    targets: Vec<(String, LevelFilter)>,
}

impl Filter {
    /// `level` and `target=level` entries separated by commas; what can't be read is left out.
    pub(crate) fn parse(text: &str) -> Filter {
        let mut filter = Filter { default: LevelFilter::Info, targets: vec![("cranelift".to_owned(), LevelFilter::Off)] };
        for entry in text.split(',').map(str::trim) {
            match entry.split_once('=') {
                Some((target, level)) => {
                    if let Ok(level) = level.trim().parse() {
                        filter.targets.push((target.trim().to_owned(), level));
                    }
                }
                None => filter.default = entry.parse().unwrap_or(filter.default),
            }
        }
        filter.targets.sort_by_key(|(target, _)| std::cmp::Reverse(target.len()));
        filter
    }

    pub(crate) fn level(&self, target: &str) -> LevelFilter {
        self.targets.iter().find(|(prefix, _)| target.starts_with(prefix.as_str())).map_or(self.default, |(_, level)| *level)
    }

    pub(crate) fn most(&self) -> LevelFilter {
        self.targets.iter().map(|(_, level)| *level).fold(self.default, Ord::max)
    }
}

/// The filter `debug.calamansi.log` asks for, and the lowest logcat priority lines are written at
/// (`debug.calamansi.log_priority`, 0 to 6), for devices whose logd keeps only errors.
#[cfg(target_os = "android")]
pub(crate) fn from_properties() -> (Filter, i32) {
    let filter = Filter::parse(&property(c"debug.calamansi.log").unwrap_or_default());
    let floor = property(c"debug.calamansi.log_priority").and_then(|text| text.parse().ok()).unwrap_or(0);
    (filter, floor.clamp(0, 6))
}

/// An Android system property, none when it is unset or empty.
#[cfg(target_os = "android")]
pub(crate) fn property(name: &std::ffi::CStr) -> Option<String> {
    use std::ffi::{c_char, c_int, CStr};
    extern "C" {
        fn __system_property_get(name: *const c_char, value: *mut c_char) -> c_int;
    }
    let mut value = [0 as c_char; 92]; // PROP_VALUE_MAX
    // SAFETY: the buffer is as big as the call asks for, which ends the value with a NUL within it
    let text = unsafe {
        __system_property_get(name.as_ptr(), value.as_mut_ptr());
        CStr::from_ptr(value.as_ptr())
    };
    Some(text.to_string_lossy().trim().to_owned()).filter(|text| !text.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_apply_to_the_longest_target_that_fits() {
        let unset = Filter::parse("");
        assert_eq!((unset.level("zakuro_core"), unset.level("cranelift_codegen::x")), (LevelFilter::Info, LevelFilter::Off));
        assert_eq!(unset.most(), LevelFilter::Info);

        let filter = Filter::parse("warn, zakuro_gpu=info,zakuro_gpu::pipelines=debug,ctr=loud,nonsense");
        assert_eq!(filter.level("ctr_runtime"), LevelFilter::Warn);
        assert_eq!(filter.level("zakuro_gpu::raster"), LevelFilter::Info);
        assert_eq!(filter.level("zakuro_gpu::pipelines"), LevelFilter::Debug);
        assert_eq!(filter.most(), LevelFilter::Debug);
    }
}
