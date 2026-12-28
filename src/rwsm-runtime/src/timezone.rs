//! macOS gets this PC's time zone. Setup leaves it on US Pacific time, and macOS's own "set
//! automatically" finds no location in a virtual Mac, so its clock was hours off everywhere else.
use crate::win::{from_wide, wide};
use std::ptr::{null, null_mut};
use windows_sys::core::s;
use windows_sys::Win32::Globalization::GetUserDefaultGeoName;
use windows_sys::Win32::System::LibraryLoader::*;
use windows_sys::Win32::System::Time::*;

/// A name such as "Asia/Bangkok". It goes into a guest command, so nothing else may pass.
fn valid(name: &str) -> bool {
    (1..=64).contains(&name.len()) && !name.starts_with(['/', '-']) && !name.ends_with('/')
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || b"/_+-".contains(&c))
}

/// The IANA name of a Windows zone ("SE Asia Standard Time") in a country ("TH"). None when Windows has
/// no ICU (before 1903) or doesn't know the zone.
fn iana(windows_zone: &str, country: Option<&str>) -> Option<String> {
    type Convert = unsafe extern "C" fn(*const u16, i32, *const u8, *mut u16, i32, *mut i32) -> i32;
    if windows_zone.is_empty() { return None; }
    let country = country.map(|c| format!("{c}\0"));
    let mut id = [0u16; 128];
    let mut status = 0;   // above 0 is a failure
    let length = unsafe {
        let icu = LoadLibraryExW(wide("icu.dll").as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if icu.is_null() { return None; }
        let convert: Convert = std::mem::transmute(GetProcAddress(icu, s!("ucal_getTimeZoneIDForWindowsID"))?);
        convert(wide(windows_zone).as_ptr(), -1, country.as_ref().map_or(null(), |c| c.as_ptr()), id.as_mut_ptr(), 127, &mut status)
    };
    if status > 0 || length <= 0 { return None; }
    Some(from_wide(&id)).filter(|name| valid(name))
}

/// This PC's time zone, by its IANA name.
pub fn host() -> Option<String> {
    unsafe {
        let mut zone: DYNAMIC_TIME_ZONE_INFORMATION = std::mem::zeroed();
        if GetDynamicTimeZoneInformation(&mut zone) == u32::MAX { return None; }
        let mut geo = [0u16; 16];
        // Two letters and the end; a region such as "001" isn't a country.
        let country = (GetUserDefaultGeoName(geo.as_mut_ptr(), 16) == 3).then(|| from_wide(&geo));
        iana(&from_wide(&zone.TimeZoneKeyName), country.as_deref())
    }
}

/// Sets it inside macOS, once per zone: a zone the user picks in macOS stays until Windows' own changes.
/// systemsetup refuses some names Windows gives (Asia/Saigon, America/Buenos_Aires, Etc/UTC) though
/// macOS has their files: those are linked the way it does it.
pub fn guest_command(zone: &str) -> Option<String> {
    valid(zone).then(|| format!("m=~/Library/RWSM/timezone; z={zone}; \
        [ x$(cat $m 2>/dev/null) = x$z ] && exit 0; [ -f /usr/share/zoneinfo/$z ] || exit 1; \
        sudo -n defaults write /Library/Preferences/com.apple.timezone.auto Active -bool false; \
        sudo -n systemsetup -settimezone $z >/dev/null 2>&1; \
        case $(readlink /etc/localtime) in */zoneinfo/$z) ;; *) \
        sudo -n ln -sfh /var/db/timezone/zoneinfo/$z /etc/localtime && notifyutil -p com.apple.system.timezone;; esac; \
        case $(readlink /etc/localtime) in */zoneinfo/$z) mkdir -p ~/Library/RWSM && echo $z > $m;; *) exit 1;; esac"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_zones() {
        for ok in ["Asia/Bangkok", "America/Argentina/Buenos_Aires", "Etc/GMT+12"] { assert!(valid(ok)); }
        for bad in ["", "/etc/passwd", "-x", "../../etc", "Asia/Bangkok; reboot", "$(reboot)", "a b"] { assert!(!valid(bad) && guest_command(bad).is_none()); }
        // The country picks the city within a Windows zone.
        for (zone, country, name) in [("SE Asia Standard Time", Some("TH"), Some("Asia/Bangkok")), ("SE Asia Standard Time", None, Some("Asia/Bangkok")),
            ("SE Asia Standard Time", Some("ID"), Some("Asia/Jakarta")), ("Pacific Standard Time", Some("US"), Some("America/Los_Angeles")),
            ("No Such Time", Some("TH"), None), ("", Some("TH"), None)] {
            assert_eq!(iana(zone, country).as_deref(), name, "{zone} {country:?}");
        }
        assert!(host().is_none_or(|zone| valid(&zone)));
        assert!(guest_command("Asia/Bangkok").unwrap().contains("z=Asia/Bangkok;"));
    }
}
