//! Safe, read-only access to Windows system time-zone flags and biases.
#![cfg(windows)]
#![deny(unsafe_op_in_unsafe_fn)]

use windows_sys::Win32::System::Time::{DYNAMIC_TIME_ZONE_INFORMATION, TIME_ZONE_ID_INVALID};

/// The native data needed to select a fixed or named local time zone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowsZoneInfo {
    /// Minutes to add to local time to obtain UTC.
    pub bias_minutes: i32,
    /// Additional standard-time minutes to add to local time.
    pub standard_bias_minutes: i32,
    /// Standard-time transition month, or zero when none exists.
    pub standard_month: u16,
    /// Daylight-time transition month, or zero when none exists.
    pub daylight_month: u16,
    /// The user has disabled automatic daylight changes.
    pub daylight_disabled: bool,
}

impl WindowsZoneInfo {
    /// Read the current system zone without changing any settings.
    #[must_use]
    pub fn system() -> Option<Self> {
        let mut info = DYNAMIC_TIME_ZONE_INFORMATION::default();
        // SAFETY: the writable structure is valid for the duration of this
        // read-only system query; Windows does not retain its pointer.
        let result = unsafe {
            ::windows_sys::Win32::System::Time::GetDynamicTimeZoneInformation(&raw mut info)
        };
        (result != TIME_ZONE_ID_INVALID).then(|| Self::from_native(&info))
    }

    fn from_native(info: &DYNAMIC_TIME_ZONE_INFORMATION) -> Self {
        Self {
            bias_minutes: info.Bias,
            standard_bias_minutes: info.StandardBias,
            standard_month: info.StandardDate.wMonth,
            daylight_month: info.DaylightDate.wMonth,
            daylight_disabled: info.DynamicDaylightTimeDisabled != 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_zone_fields_are_copied_without_interpreting_calendar_rules() {
        let mut info = DYNAMIC_TIME_ZONE_INFORMATION {
            Bias: 300,
            StandardBias: -15,
            DynamicDaylightTimeDisabled: 1,
            ..DYNAMIC_TIME_ZONE_INFORMATION::default()
        };
        info.StandardDate.wMonth = 11;
        info.DaylightDate.wMonth = 3;
        assert_eq!(
            WindowsZoneInfo::from_native(&info),
            WindowsZoneInfo {
                bias_minutes: 300,
                standard_bias_minutes: -15,
                standard_month: 11,
                daylight_month: 3,
                daylight_disabled: true,
            }
        );
        info.DynamicDaylightTimeDisabled = 0;
        info.StandardDate.wMonth = 0;
        info.DaylightDate.wMonth = 0;
        assert_eq!(
            WindowsZoneInfo::from_native(&info),
            WindowsZoneInfo {
                bias_minutes: 300,
                standard_bias_minutes: -15,
                standard_month: 0,
                daylight_month: 0,
                daylight_disabled: false,
            }
        );
    }
}
