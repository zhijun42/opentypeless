use std::{cell::RefCell, ffi::c_void, path::Path, time::Duration};

use objc2::{
    msg_send, msg_send_id, rc::Allocated, rc::Retained, runtime::AnyClass, runtime::AnyObject,
};
use serde::{Deserialize, Serialize};

pub(super) const START_CUE_DURATION: Duration = Duration::from_millis(240);
const UTF8: u32 = 0x0800_0100;
const OUTPUT_VOLUME: AudioProperty = AudioProperty::output(*b"vmvc");
const OUTPUT_MUTE: AudioProperty = AudioProperty::output(*b"mute");

#[repr(C)]
struct AudioProperty {
    selector: u32,
    scope: u32,
    element: u32,
}

impl AudioProperty {
    const fn global(selector: [u8; 4]) -> Self {
        Self {
            selector: u32::from_be_bytes(selector),
            scope: u32::from_be_bytes(*b"glob"),
            element: 0,
        }
    }

    const fn output(selector: [u8; 4]) -> Self {
        Self {
            scope: u32::from_be_bytes(*b"outp"),
            ..Self::global(selector)
        }
    }
}

#[link(name = "CoreAudio", kind = "framework")]
extern "C" {
    fn AudioObjectGetPropertyData(
        object: u32,
        property: *const AudioProperty,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
        value: *mut c_void,
    ) -> i32;
    fn AudioObjectSetPropertyData(
        object: u32,
        property: *const AudioProperty,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: u32,
        value: *const c_void,
    ) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFStringGetCString(
        value: *const c_void,
        buffer: *mut std::ffi::c_char,
        size: isize,
        encoding: u32,
    ) -> u8;
    fn CFRelease(value: *const c_void);
}

fn read_property<T: Default>(device: u32, property: &AudioProperty) -> Option<T> {
    let mut result = T::default();
    let expected = std::mem::size_of::<T>() as u32;
    let mut size = expected;
    let status = unsafe {
        AudioObjectGetPropertyData(
            device,
            property,
            0,
            std::ptr::null(),
            &mut size,
            std::ptr::from_mut(&mut result).cast(),
        )
    };
    (status == 0 && size == expected).then_some(result)
}

fn write_property<T>(device: u32, property: &AudioProperty, value: T) -> bool {
    unsafe {
        AudioObjectSetPropertyData(
            device,
            property,
            0,
            std::ptr::null(),
            std::mem::size_of::<T>() as u32,
            std::ptr::from_ref(&value).cast(),
        ) == 0
    }
}

fn default_output() -> Option<u32> {
    read_property::<u32>(1, &AudioProperty::global(*b"dOut")).filter(|&id| id != 0)
}

fn device_uid(device: u32) -> Option<String> {
    let value = read_property::<*const c_void>(device, &AudioProperty::global(*b"uid "))?;
    if value.is_null() {
        return None;
    }
    let mut buffer = [0; 1024];
    let copied = unsafe {
        let copied = CFStringGetCString(value, buffer.as_mut_ptr(), buffer.len() as isize, UTF8);
        CFRelease(value);
        copied != 0
    };
    copied.then(|| {
        unsafe { std::ffi::CStr::from_ptr(buffer.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    })
}

pub(super) fn output_muted() -> Option<bool> {
    read_property::<u32>(default_output()?, &OUTPUT_MUTE).map(|value| value != 0)
}

pub(super) fn set_output_mute(muted: bool) -> bool {
    default_output().is_some_and(|device| write_property(device, &OUTPUT_MUTE, u32::from(muted)))
}

#[derive(Deserialize, Serialize)]
struct VolumeDuck {
    device: u32,
    uid: String,
    original: f32,
    reduced: f32,
}

impl VolumeDuck {
    fn should_restore(&self, current: f32) -> bool {
        (current - self.reduced).abs() < 0.01 || (current - self.original).abs() < 0.01
    }
}

pub(super) fn duck_output(marker: &Path) -> bool {
    if marker.exists() {
        return true;
    }
    let Some(device) = default_output() else {
        return false;
    };
    if read_property::<u32>(device, &OUTPUT_MUTE).is_some_and(|value| value != 0) {
        return false;
    }
    let Some(original) =
        read_property::<f32>(device, &OUTPUT_VOLUME).filter(|level| (0.03..=1.0).contains(level))
    else {
        return false;
    };
    let Some(uid) = device_uid(device) else {
        return false;
    };
    let reduced = original * 0.55;
    let duck = VolumeDuck {
        device,
        uid,
        original,
        reduced,
    };
    let Ok(restore_info) = serde_json::to_vec(&duck) else {
        return false;
    };
    if std::fs::write(marker, restore_info).is_err() {
        return false;
    }

    if write_property(device, &OUTPUT_VOLUME, reduced) {
        true
    } else {
        !super::output_mute::remove_restore_marker(marker)
    }
}

pub(super) fn restore_duck(marker: &Path) -> bool {
    let Ok(data) = std::fs::read(marker) else {
        return !marker.exists();
    };
    let Ok(duck) = serde_json::from_slice::<VolumeDuck>(&data) else {
        return false;
    };
    if !(0.0..=1.0).contains(&duck.original) || !(0.0..duck.original).contains(&duck.reduced) {
        return false;
    }
    let Some(device) = [Some(duck.device), default_output()]
        .into_iter()
        .flatten()
        .find(|&id| device_uid(id).as_deref() == Some(duck.uid.as_str()))
    else {
        return false;
    };
    let Some(current) = read_property::<f32>(device, &OUTPUT_VOLUME) else {
        return false;
    };
    if duck.should_restore(current) && !write_property(device, &OUTPUT_VOLUME, duck.original) {
        return false;
    }
    super::output_mute::remove_restore_marker(marker)
}

thread_local! {
    static START_CUE: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
}

pub(super) fn prepare_start_cue() {
    START_CUE.with_borrow_mut(|cached| {
        if cached.is_some() { return; }
        *cached = objc2::rc::autoreleasepool(|_| unsafe {
            let data_class = AnyClass::get("NSData")?;
            let sound_class = AnyClass::get("NSSound")?;
            let wav = start_cue_wav();
            let data: Retained<AnyObject> = msg_send_id![data_class, dataWithBytes: wav.as_ptr().cast::<c_void>(), length: wav.len()];
            let sound: Allocated<AnyObject> = msg_send_id![sound_class, alloc];
            msg_send_id![sound, initWithData: &*data]
        });
    });
}

pub(super) fn play_start_cue() -> bool {
    prepare_start_cue();
    START_CUE.with_borrow(|cached| {
        cached.as_ref().is_some_and(|sound| unsafe {
            let _: bool = msg_send![sound, stop];
            msg_send![sound, play]
        })
    })
}

fn start_cue_wav() -> Vec<u8> {
    const RATE: u32 = 24_000;
    let samples = RATE * START_CUE_DURATION.as_millis() as u32 / 1000;
    let bytes = samples * 2;
    let mut wav = Vec::with_capacity((44 + bytes) as usize);
    wav.extend(b"RIFF");
    wav.extend((36 + bytes).to_le_bytes());
    wav.extend(b"WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00");
    wav.extend(RATE.to_le_bytes());
    wav.extend((RATE * 2).to_le_bytes());
    wav.extend(b"\x02\x00\x10\x00data");
    wav.extend(bytes.to_le_bytes());
    for frame in 0..samples {
        let time = frame as f32 / RATE as f32;
        let mut sample = 0.0;
        for (offset, frequency) in [(0.0, 660.0), (0.07, 990.0)] {
            let elapsed = time - offset;
            if (0.0..0.16).contains(&elapsed) {
                let envelope = if elapsed < 0.012 {
                    elapsed / 0.012
                } else {
                    (-50.0 * (elapsed - 0.012)).exp()
                };
                sample += (elapsed * frequency * std::f32::consts::TAU).sin() * envelope * 0.29;
            }
        }
        wav.extend(((sample * f32::from(i16::MAX)) as i16).to_le_bytes());
    }
    wav
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_external_volume_adjustment_is_left_in_place() {
        let duck = VolumeDuck {
            device: 1,
            uid: "speaker".into(),
            original: 0.8,
            reduced: 0.44,
        };
        assert!(duck.should_restore(0.44));
        assert!(!duck.should_restore(0.6));
    }
}
