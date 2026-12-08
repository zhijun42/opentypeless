use std::{ffi::c_void, mem::size_of_val, ptr::NonNull};

use super::{DeviceTrait, HostTrait};
use objc2_core_audio::{
    kAudioDevicePropertyTransportType, kAudioDeviceTransportTypeBuiltIn,
    kAudioDeviceTransportTypeContinuityCaptureWired as CONTINUITY_WIRED,
    kAudioDeviceTransportTypeContinuityCaptureWireless as CONTINUITY_WIRELESS,
    kAudioHardwarePropertyTranslateUIDToDevice, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyScopeGlobal, kAudioObjectSystemObject, AudioObjectGetPropertyData,
    AudioObjectPropertyAddress,
};
use objc2_core_foundation::{CFRetained, CFString};

const LEGACY_CONTINUITY_TRANSPORT: u32 = u32::from_be_bytes(*b"ccap");

fn allows_input_transport(transport: u32) -> bool {
    !matches!(
        transport,
        LEGACY_CONTINUITY_TRANSPORT | CONTINUITY_WIRED | CONTINUITY_WIRELESS
    )
}

fn read_u32(object: u32, selector: u32, qualifier: Option<&*const CFString>) -> Option<u32> {
    let address = AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    };
    let (qualifier_size, qualifier_data) = qualifier.map_or((0, std::ptr::null()), |uid| {
        (
            size_of_val(uid) as u32,
            std::ptr::from_ref(uid).cast::<c_void>(),
        )
    });
    let mut value = 0u32;
    let expected_size = size_of_val(&value) as u32;
    let mut size = expected_size;
    // Both properties return one UInt32. The optional qualifier points to a live CFStringRef.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&address),
            qualifier_size,
            qualifier_data,
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast(),
        )
    };
    (status == 0 && size == expected_size).then_some(value)
}

fn allowed_transport(device: &cpal::Device) -> Option<u32> {
    let id = device.id().ok()?;
    let uid = CFString::from_str(id.id());
    let uid_ref: *const CFString = CFRetained::as_ptr(&uid).as_ptr();
    let object = read_u32(
        kAudioObjectSystemObject as u32,
        kAudioHardwarePropertyTranslateUIDToDevice,
        Some(&uid_ref),
    )?;
    read_u32(object, kAudioDevicePropertyTransportType, None)
        .filter(|&kind| allows_input_transport(kind))
}

pub(super) fn input_devices(host: &cpal::Host) -> impl Iterator<Item = (cpal::Device, u32)> {
    // Check transport first because CPAL's input_devices probes stream formats as it iterates.
    host.devices().into_iter().flatten().filter_map(|device| {
        let transport = allowed_transport(&device)?;
        device.supports_input().then_some((device, transport))
    })
}

pub(super) fn system_input_device(host: &cpal::Host) -> Option<cpal::Device> {
    host.default_input_device()
        .filter(|device| allowed_transport(device).is_some())
}

pub(super) fn default_input_device(host: &cpal::Host) -> Option<cpal::Device> {
    system_input_device(host).or_else(|| {
        input_devices(host)
            .min_by_key(|(_, transport)| *transport != kAudioDeviceTransportTypeBuiltIn)
            .map(|(device, _)| device)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_core_audio::kAudioDeviceTransportTypeUSB;

    #[test]
    fn excludes_all_continuity_transports_and_keeps_regular_microphones() {
        for transport in [
            LEGACY_CONTINUITY_TRANSPORT,
            CONTINUITY_WIRED,
            CONTINUITY_WIRELESS,
        ] {
            assert!(!allows_input_transport(transport));
        }
        assert!(allows_input_transport(kAudioDeviceTransportTypeBuiltIn));
        assert!(allows_input_transport(kAudioDeviceTransportTypeUSB));
    }
}
