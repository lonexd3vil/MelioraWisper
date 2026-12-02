//! The microphones this Mac offers, and which one is the system's input.
//!
//! The picker in Settings and the system's Sound settings are one setting:
//! choosing here changes the system default input, and a change made in Sound
//! settings is read back the next time the list is asked for. Capture opens
//! "the default input device", so whichever is chosen is what dictation hears.

use serde::Serialize;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct InputRow {
    /// The system's id for the device; only meaningful until it is unplugged.
    pub id: u32,
    pub name: String,
    /// This is the system's default input right now.
    pub current: bool,
}

#[cfg(target_os = "macos")]
mod mac {
    use super::InputRow;
    use std::ffi::c_void;

    #[repr(C)]
    struct Address {
        selector: u32,
        scope: u32,
        element: u32,
    }

    #[link(name = "CoreAudio", kind = "framework")]
    extern "C" {
        fn AudioObjectGetPropertyDataSize(
            object: u32,
            address: *const Address,
            qualifier_size: u32,
            qualifier: *const c_void,
            size: *mut u32,
        ) -> i32;
        fn AudioObjectGetPropertyData(
            object: u32,
            address: *const Address,
            qualifier_size: u32,
            qualifier: *const c_void,
            size: *mut u32,
            data: *mut c_void,
        ) -> i32;
        fn AudioObjectSetPropertyData(
            object: u32,
            address: *const Address,
            qualifier_size: u32,
            qualifier: *const c_void,
            size: u32,
            data: *const c_void,
        ) -> i32;
    }

    const fn code(text: &[u8; 4]) -> u32 {
        u32::from_be_bytes(*text)
    }
    const SYSTEM: u32 = 1;
    const GLOBAL: u32 = code(b"glob");
    const INPUT: u32 = code(b"inpt");
    const DEVICES: u32 = code(b"dev#");
    const DEFAULT_INPUT: u32 = code(b"dIn ");
    const STREAM_CONFIG: u32 = code(b"slay");
    const NAME: u32 = code(b"lnam");

    fn address(selector: u32, scope: u32) -> Address {
        Address {
            selector,
            scope,
            element: 0,
        }
    }

    fn default_input() -> u32 {
        let mut id = 0u32;
        let mut size = 4u32;
        let at = address(DEFAULT_INPUT, GLOBAL);
        unsafe {
            AudioObjectGetPropertyData(
                SYSTEM,
                &at,
                0,
                std::ptr::null(),
                &mut size,
                &mut id as *mut u32 as *mut c_void,
            );
        }
        id
    }

    /// Whether the device has any input channel: outputs and virtual sinks are
    /// not microphones.
    fn has_input(device: u32) -> bool {
        let at = address(STREAM_CONFIG, INPUT);
        let mut size = 0u32;
        unsafe {
            if AudioObjectGetPropertyDataSize(device, &at, 0, std::ptr::null(), &mut size) != 0
                || size < 8
            {
                return false;
            }
            let mut bytes = vec![0u8; size as usize];
            if AudioObjectGetPropertyData(
                device,
                &at,
                0,
                std::ptr::null(),
                &mut size,
                bytes.as_mut_ptr() as *mut c_void,
            ) != 0
            {
                return false;
            }
            let buffers = u32::from_ne_bytes(bytes[0..4].try_into().unwrap()) as usize;
            // AudioBufferList: a count, padding, then 16-byte AudioBuffers
            // whose first field is the channel count.
            (0..buffers).any(|index| {
                let at = 8 + index * 16;
                bytes.len() >= at + 4
                    && u32::from_ne_bytes(bytes[at..at + 4].try_into().unwrap()) > 0
            })
        }
    }

    fn name(device: u32) -> String {
        use objc2::msg_send;
        use objc2::runtime::AnyObject;
        let at = address(NAME, GLOBAL);
        let mut string: *mut AnyObject = std::ptr::null_mut();
        let mut size = std::mem::size_of::<*mut AnyObject>() as u32;
        unsafe {
            let status = AudioObjectGetPropertyData(
                device,
                &at,
                0,
                std::ptr::null(),
                &mut size,
                &mut string as *mut *mut AnyObject as *mut c_void,
            );
            if status != 0 || string.is_null() {
                return String::new();
            }
            // A CFString is an NSString; the property hands over ownership.
            let utf8: *const std::os::raw::c_char = msg_send![string, UTF8String];
            let text = if utf8.is_null() {
                String::new()
            } else {
                std::ffi::CStr::from_ptr(utf8).to_string_lossy().into_owned()
            };
            let _: () = msg_send![string, release];
            text
        }
    }

    pub fn list() -> Vec<InputRow> {
        let at = address(DEVICES, GLOBAL);
        let mut size = 0u32;
        let current = default_input();
        let mut rows = Vec::new();
        unsafe {
            if AudioObjectGetPropertyDataSize(SYSTEM, &at, 0, std::ptr::null(), &mut size) != 0 {
                return rows;
            }
            let mut ids = vec![0u32; size as usize / 4];
            if AudioObjectGetPropertyData(
                SYSTEM,
                &at,
                0,
                std::ptr::null(),
                &mut size,
                ids.as_mut_ptr() as *mut c_void,
            ) != 0
            {
                return rows;
            }
            for id in ids {
                if id == 0 || !has_input(id) {
                    continue;
                }
                let label = name(id);
                if label.is_empty() {
                    continue;
                }
                rows.push(InputRow {
                    id,
                    name: label,
                    current: id == current,
                });
            }
        }
        rows
    }

    pub fn set_default(id: u32) -> Result<(), String> {
        if !list().iter().any(|row| row.id == id) {
            return Err("That microphone is no longer connected.".into());
        }
        let at = address(DEFAULT_INPUT, GLOBAL);
        let status = unsafe {
            AudioObjectSetPropertyData(
                SYSTEM,
                &at,
                0,
                std::ptr::null(),
                4,
                &id as *const u32 as *const c_void,
            )
        };
        if status == 0 {
            Ok(())
        } else {
            Err(format!("macOS would not switch the input ({status})."))
        }
    }
}

/// Every microphone, the system's current one marked.
pub fn list() -> Vec<InputRow> {
    #[cfg(target_os = "macos")]
    {
        mac::list()
    }
    #[cfg(not(target_os = "macos"))]
    {
        use cpal::traits::{DeviceTrait, HostTrait};
        let host = cpal::default_host();
        let default = host
            .default_input_device()
            .and_then(|device| device.name().ok());
        host.input_devices()
            .map(|devices| {
                devices
                    .filter_map(|device| device.name().ok())
                    .enumerate()
                    .map(|(index, name)| InputRow {
                        id: index as u32,
                        current: default.as_deref() == Some(name.as_str()),
                        name,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Makes [id] the system's default input.
pub fn set_default(id: u32) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        mac::set_default(id)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = id;
        Err("Change the input in the system's sound settings.".into())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn lists_inputs_with_one_current() {
        let rows = super::list();
        eprintln!("{rows:?}");
        assert!(rows.iter().filter(|row| row.current).count() <= 1);
    }
}
