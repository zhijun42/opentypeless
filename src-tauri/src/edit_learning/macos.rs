//! Reads the focused text field through the macOS Accessibility API.

use std::ffi::c_void;

use super::analysis::FieldSnapshot;

type CfTypeRef = *const c_void;
type CfStringRef = *const c_void;
type AxUiElementRef = *const c_void;
type AxError = i32;

const AX_SUCCESS: AxError = 0;
const CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
/// Larger fields are documents, not the message box the user just dictated into.
const MAX_FIELD_UTF16: isize = 20_000;
const AX_MESSAGING_TIMEOUT_SECONDS: f32 = 0.5;

#[repr(C)]
struct CfRange {
    location: isize,
    length: isize,
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXUIElementCreateSystemWide() -> AxUiElementRef;
    fn AXUIElementCopyAttributeValue(
        element: AxUiElementRef,
        attribute: CfStringRef,
        value: *mut CfTypeRef,
    ) -> AxError;
    fn AXUIElementIsAttributeSettable(
        element: AxUiElementRef,
        attribute: CfStringRef,
        settable: *mut u8,
    ) -> AxError;
    fn AXUIElementCopyParameterizedAttributeValue(
        element: AxUiElementRef,
        attribute: CfStringRef,
        parameter: CfTypeRef,
        value: *mut CfTypeRef,
    ) -> AxError;
    fn AXUIElementGetPid(element: AxUiElementRef, pid: *mut i32) -> AxError;
    fn AXUIElementSetMessagingTimeout(element: AxUiElementRef, timeout: f32) -> AxError;
    fn AXValueGetTypeID() -> usize;
    fn AXValueGetValue(value: CfTypeRef, value_type: u32, data: *mut c_void) -> bool;
    fn AXValueCreate(value_type: u32, data: *const c_void) -> CfTypeRef;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: CfTypeRef);
    fn CFGetTypeID(cf: CfTypeRef) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFNumberGetValue(value: CfTypeRef, number_type: isize, data: *mut c_void) -> u8;
    fn CFURLGetTypeID() -> usize;
    fn CFURLGetString(value: CfTypeRef) -> CfStringRef;
    fn CFHash(cf: CfTypeRef) -> usize;
    fn CFStringGetLength(string: CfStringRef) -> isize;
    fn CFStringGetCharacters(string: CfStringRef, range: CfRange, buffer: *mut u16);
    fn CFStringCreateWithBytes(
        allocator: *const c_void,
        bytes: *const u8,
        num_bytes: isize,
        encoding: u32,
        is_external_representation: u8,
    ) -> CfStringRef;
}

struct Owned(std::ptr::NonNull<c_void>);

impl Owned {
    fn new(value: CfTypeRef) -> Option<Self> {
        std::ptr::NonNull::new(value.cast_mut()).map(Self)
    }

    fn as_ptr(&self) -> CfTypeRef {
        self.0.as_ptr()
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { CFRelease(self.as_ptr()) }
    }
}

fn cf_string(text: &str) -> Option<Owned> {
    Owned::new(unsafe {
        CFStringCreateWithBytes(
            std::ptr::null(),
            text.as_ptr(),
            text.len() as isize,
            CF_STRING_ENCODING_UTF8,
            0,
        )
    })
}

fn copy_attribute(element: AxUiElementRef, name: &str) -> Option<Owned> {
    let name = cf_string(name)?;
    let mut value: CfTypeRef = std::ptr::null();
    let status = unsafe { AXUIElementCopyAttributeValue(element, name.as_ptr(), &mut value) };
    if status != AX_SUCCESS {
        return None;
    }
    Owned::new(value)
}

fn string_value(value: &Owned) -> Option<String> {
    read_cf_string(value.as_ptr())
}

fn read_cf_string(value: CfStringRef) -> Option<String> {
    unsafe {
        if value.is_null() || CFGetTypeID(value) != CFStringGetTypeID() {
            return None;
        }
        let length = CFStringGetLength(value);
        if !(0..=MAX_FIELD_UTF16).contains(&length) {
            return None;
        }
        let mut buffer = vec![0u16; length as usize];
        CFStringGetCharacters(
            value,
            CfRange {
                location: 0,
                length,
            },
            buffer.as_mut_ptr(),
        );
        Some(String::from_utf16_lossy(&buffer))
    }
}

fn copy_string(element: AxUiElementRef, name: &str) -> Option<String> {
    string_value(&copy_attribute(element, name)?)
}

fn optional_subrole_status(status: AxError) -> Result<bool, ()> {
    match status {
        AX_SUCCESS => Ok(true),
        -25205 | -25212 => Ok(false),
        _ => Err(()),
    }
}

fn copy_optional_subrole(element: AxUiElementRef) -> Result<Option<String>, ()> {
    let name = cf_string("AXSubrole").ok_or(())?;
    let mut value: CfTypeRef = std::ptr::null();
    let status = unsafe { AXUIElementCopyAttributeValue(element, name.as_ptr(), &mut value) };
    let value = Owned::new(value);
    if !optional_subrole_status(status)? {
        return Ok(None);
    }
    let value = value.ok_or(())?;
    string_value(&value).map(Some).ok_or(())
}

fn is_settable(element: AxUiElementRef, name: &str) -> bool {
    let Some(name) = cf_string(name) else {
        return false;
    };
    let mut settable = 0u8;
    let status = unsafe { AXUIElementIsAttributeSettable(element, name.as_ptr(), &mut settable) };
    status == AX_SUCCESS && settable != 0
}

fn allows_learning_role(role: Option<&str>, subrole: Option<&str>) -> bool {
    matches!(role, Some("AXTextField" | "AXTextArea" | "AXComboBox"))
        && subrole != Some("AXSecureTextField")
}

fn snapshot_from_metadata(
    identity: (i32, usize),
    role: Option<&str>,
    subrole: Option<&str>,
    editable: bool,
    read_text: impl FnOnce() -> Option<String>,
) -> Option<FieldSnapshot> {
    let secure = role == Some("AXSecureTextField") || subrole == Some("AXSecureTextField");
    if secure {
        return Some(FieldSnapshot {
            identity,
            value: String::new(),
            editable: false,
            secure,
        });
    }
    if !allows_learning_role(role, subrole) {
        return None;
    }
    Some(FieldSnapshot {
        identity,
        value: if editable {
            read_text()?
        } else {
            String::new()
        },
        editable,
        secure,
    })
}

pub fn focused_field() -> Option<FieldSnapshot> {
    if !crate::pipeline::is_accessibility_trusted() {
        return None;
    }
    let system = Owned::new(unsafe { AXUIElementCreateSystemWide() })?;
    unsafe {
        AXUIElementSetMessagingTimeout(system.as_ptr(), AX_MESSAGING_TIMEOUT_SECONDS);
    }
    let focused = copy_attribute(system.as_ptr(), "AXFocusedUIElement")?;
    if unsafe { AXUIElementSetMessagingTimeout(focused.as_ptr(), AX_MESSAGING_TIMEOUT_SECONDS) }
        != AX_SUCCESS
    {
        return None;
    }
    let mut pid = 0;
    if unsafe { AXUIElementGetPid(focused.as_ptr(), &mut pid) } != AX_SUCCESS
        || pid == std::process::id() as i32
    {
        return None;
    }
    // CFHash agrees with CFEqual, so it is stable for the same remote element across copies.
    let identity = (pid, unsafe { CFHash(focused.as_ptr()) });
    let role = copy_string(focused.as_ptr(), "AXRole");
    let subrole = copy_optional_subrole(focused.as_ptr()).ok()?;
    let editable = is_settable(focused.as_ptr(), "AXValue");
    snapshot_from_metadata(
        identity,
        role.as_deref(),
        subrole.as_deref(),
        editable,
        || copy_string(focused.as_ptr(), "AXValue"),
    )
}

pub(crate) fn focused_window_title(expected_pid: u32) -> Option<String> {
    if !crate::pipeline::is_accessibility_trusted() {
        return None;
    }
    let system = Owned::new(unsafe { AXUIElementCreateSystemWide() })?;
    if unsafe { AXUIElementSetMessagingTimeout(system.as_ptr(), AX_MESSAGING_TIMEOUT_SECONDS) }
        != AX_SUCCESS
    {
        return None;
    }
    let application = copy_attribute(system.as_ptr(), "AXFocusedApplication")?;
    let mut process_id = 0;
    if unsafe { AXUIElementGetPid(application.as_ptr(), &mut process_id) } != AX_SUCCESS
        || process_id <= 0
        || process_id as u32 != expected_pid
    {
        return None;
    }
    let window = copy_attribute(application.as_ptr(), "AXFocusedWindow")?;
    copy_string(window.as_ptr(), "AXTitle")
}

pub(crate) fn focused_field_identity(expected_pid: u32) -> Option<u64> {
    if !crate::pipeline::is_accessibility_trusted() {
        return None;
    }
    let system = Owned::new(unsafe { AXUIElementCreateSystemWide() })?;
    if unsafe { AXUIElementSetMessagingTimeout(system.as_ptr(), AX_MESSAGING_TIMEOUT_SECONDS) }
        != AX_SUCCESS
    {
        return None;
    }
    let focused = copy_attribute(system.as_ptr(), "AXFocusedUIElement")?;
    let mut pid = 0;
    if unsafe { AXUIElementGetPid(focused.as_ptr(), &mut pid) } != AX_SUCCESS
        || pid <= 0
        || pid as u32 != expected_pid
        || pid as u32 == std::process::id()
    {
        return None;
    }
    if unsafe { AXUIElementSetMessagingTimeout(focused.as_ptr(), AX_MESSAGING_TIMEOUT_SECONDS) }
        != AX_SUCCESS
    {
        return None;
    }
    let role = copy_string(focused.as_ptr(), "AXRole");
    let subrole = copy_optional_subrole(focused.as_ptr()).ok()?;
    if !matches!(
        role.as_deref(),
        Some("AXTextField" | "AXTextArea" | "AXComboBox")
    ) || subrole.as_deref() == Some("AXSecureTextField")
    {
        return None;
    }
    Some(unsafe { CFHash(focused.as_ptr()) } as u64)
}

pub(crate) fn focused_field_has_selected_range(identity: u64) -> bool {
    let Some(system) = Owned::new(unsafe { AXUIElementCreateSystemWide() }) else {
        return false;
    };
    unsafe { AXUIElementSetMessagingTimeout(system.as_ptr(), AX_MESSAGING_TIMEOUT_SECONDS) };
    let Some(focused) = copy_attribute(system.as_ptr(), "AXFocusedUIElement") else {
        return false;
    };
    if unsafe { CFHash(focused.as_ptr()) } as u64 != identity {
        return true;
    }
    selected_range(&focused).is_some_and(|range| range.length > 0)
}

fn selected_range(field: &Owned) -> Option<CfRange> {
    let value = copy_attribute(field.as_ptr(), "AXSelectedTextRange")?;
    if unsafe { CFGetTypeID(value.as_ptr()) != AXValueGetTypeID() } {
        return None;
    }
    let mut range = CfRange {
        location: 0,
        length: 0,
    };
    // kAXValueCFRangeType = 4. Reading the range avoids fetching any selected text.
    (unsafe { AXValueGetValue(value.as_ptr(), 4, (&mut range as *mut CfRange).cast()) }
        && range.location >= 0
        && range.length >= 0)
        .then_some(range)
}

pub(crate) struct RevisionField {
    element: Owned,
    pub window: usize,
    pub identity: u64,
    pub multiline: bool,
}

pub(crate) fn focused_revision_context(pid: i32) -> Option<(usize, Option<RevisionField>)> {
    if !crate::pipeline::is_accessibility_trusted() {
        return None;
    }
    let system = Owned::new(unsafe { AXUIElementCreateSystemWide() })?;
    unsafe { AXUIElementSetMessagingTimeout(system.as_ptr(), 0.08) };
    let application = copy_attribute(system.as_ptr(), "AXFocusedApplication")?;
    let mut focused_pid = 0;
    if unsafe { AXUIElementGetPid(application.as_ptr(), &mut focused_pid) } != AX_SUCCESS
        || focused_pid != pid
    {
        return None;
    }
    let window = copy_attribute(application.as_ptr(), "AXFocusedWindow")?;
    let window = unsafe { CFHash(window.as_ptr()) };
    Some((window, revision_field_in_window(&system, pid, window)))
}

fn revision_field_in_window(system: &Owned, pid: i32, window: usize) -> Option<RevisionField> {
    let element = copy_attribute(system.as_ptr(), "AXFocusedUIElement")?;
    let mut element_pid = 0;
    if unsafe { AXUIElementGetPid(element.as_ptr(), &mut element_pid) } != AX_SUCCESS
        || element_pid != pid
    {
        return None;
    }
    if unsafe { AXUIElementSetMessagingTimeout(element.as_ptr(), 0.08) } != AX_SUCCESS {
        return None;
    }
    let role = copy_string(element.as_ptr(), "AXRole");
    let subrole = copy_optional_subrole(element.as_ptr()).ok()?;
    if !allows_learning_role(role.as_deref(), subrole.as_deref()) {
        return None;
    }
    Some(RevisionField {
        window,
        identity: unsafe { CFHash(element.as_ptr()) } as u64,
        multiline: role.as_deref() == Some("AXTextArea"),
        element,
    })
}

impl RevisionField {
    pub(crate) fn composer(&self) -> Option<String> {
        let name = cf_string("AXValue")?;
        let mut value = std::ptr::null();
        let status = unsafe {
            AXUIElementCopyAttributeValue(self.element.as_ptr(), name.as_ptr(), &mut value)
        };
        let value = Owned::new(value);
        match status {
            AX_SUCCESS => value
                .as_ref()
                .and_then(string_value)
                .or_else(|| self.composer_range()),
            -25212 => self.composer_range().or_else(|| Some(String::new())),
            -25205 => self.composer_range(),
            _ => None,
        }
    }

    fn composer_range(&self) -> Option<String> {
        let length = self.character_count()?;
        (length <= MAX_FIELD_UTF16 as usize).then_some(())?;
        if length == 0 {
            return Some(String::new());
        }
        self.string_for_range(0, length)
    }

    pub(crate) fn is_codex_web_content(&self) -> bool {
        // The Codex renderer lives in a local WebArea inside the desktop app, which also hosts ChatGPT.
        let mut parent = copy_attribute(self.element.as_ptr(), "AXParent");
        for _ in 0..16 {
            let Some(node) = parent else { return false };
            match copy_string(node.as_ptr(), "AXRole").as_deref() {
                Some("AXWebArea") => {
                    let url = copy_attribute(node.as_ptr(), "AXURL");
                    return url
                        .as_ref()
                        .and_then(|url| unsafe {
                            if CFGetTypeID(url.as_ptr()) == CFURLGetTypeID() {
                                read_cf_string(CFURLGetString(url.as_ptr()))
                            } else {
                                string_value(url)
                            }
                        })
                        .is_some_and(|url| url.starts_with("app://-/"));
                }
                Some("AXWindow") => return false,
                _ => parent = copy_attribute(node.as_ptr(), "AXParent"),
            }
        }
        false
    }

    pub(crate) fn caret(&self) -> Option<usize> {
        let selection = selected_range(&self.element)?;
        (selection.length == 0).then_some(selection.location as usize)
    }

    pub(crate) fn selected_fragment(&self) -> Option<String> {
        if !(1..=2_048).contains(&selected_range(&self.element)?.length) {
            return None;
        }
        let text = copy_string(self.element.as_ptr(), "AXSelectedText")?;
        (!text.trim().is_empty() && text.encode_utf16().count() <= 2_048).then_some(text)
    }

    pub(crate) fn near_caret(&self, before: usize, after: usize) -> Option<(String, usize)> {
        let caret = self.caret()?;
        let length = self.character_count()?;
        if caret > length {
            return None;
        }
        let start = caret.saturating_sub(before);
        let end = caret.saturating_add(after).min(length);
        Some((self.string_for_range(start, end - start)?, caret - start))
    }

    fn character_count(&self) -> Option<usize> {
        let count = copy_attribute(self.element.as_ptr(), "AXNumberOfCharacters")?;
        let mut length: i64 = 0;
        unsafe {
            if CFGetTypeID(count.as_ptr()) != CFNumberGetTypeID()
                || CFNumberGetValue(count.as_ptr(), 4, (&mut length as *mut i64).cast()) == 0
            {
                return None;
            }
        }
        usize::try_from(length).ok()
    }

    fn string_for_range(&self, start: usize, length: usize) -> Option<String> {
        let name = cf_string("AXStringForRange")?;
        let range = CfRange {
            location: start as isize,
            length: length as isize,
        };
        let parameter = Owned::new(unsafe { AXValueCreate(4, (&range as *const CfRange).cast()) })?;
        let mut value = std::ptr::null();
        let status = unsafe {
            AXUIElementCopyParameterizedAttributeValue(
                self.element.as_ptr(),
                name.as_ptr(),
                parameter.as_ptr(),
                &mut value,
            )
        };
        let value = Owned::new(value);
        if status != AX_SUCCESS {
            return None;
        }
        let text = string_value(&value?)?;
        (text.encode_utf16().count() == length).then_some(text)
    }
}

fn selection_attribute_allows_copy(status: AxError) -> Result<bool, ()> {
    match status {
        AX_SUCCESS => Ok(false),
        -25205 => Ok(true),
        _ => Err(()),
    }
}

pub(crate) fn selected_text() -> Option<Result<Option<String>, crate::selection::SelectionError>> {
    if !crate::pipeline::is_accessibility_trusted() {
        return Some(Err(crate::selection::SelectionError::ReadFailed));
    }
    let Some(system) = Owned::new(unsafe { AXUIElementCreateSystemWide() }) else {
        return Some(Err(crate::selection::SelectionError::ReadFailed));
    };
    if unsafe { AXUIElementSetMessagingTimeout(system.as_ptr(), AX_MESSAGING_TIMEOUT_SECONDS) }
        != AX_SUCCESS
    {
        return Some(Err(crate::selection::SelectionError::ReadFailed));
    }
    let Some(focused) = copy_attribute(system.as_ptr(), "AXFocusedUIElement") else {
        return Some(Err(crate::selection::SelectionError::ReadFailed));
    };
    let mut pid = 0;
    if unsafe { AXUIElementGetPid(focused.as_ptr(), &mut pid) } != AX_SUCCESS
        || pid == std::process::id() as i32
    {
        return Some(Err(crate::selection::SelectionError::ReadFailed));
    }
    if unsafe { AXUIElementSetMessagingTimeout(focused.as_ptr(), AX_MESSAGING_TIMEOUT_SECONDS) }
        != AX_SUCCESS
    {
        return Some(Err(crate::selection::SelectionError::ReadFailed));
    }
    let role = copy_string(focused.as_ptr(), "AXRole");
    let subrole = match copy_optional_subrole(focused.as_ptr()) {
        Ok(subrole) => subrole,
        Err(()) => return Some(Err(crate::selection::SelectionError::ReadFailed)),
    };
    if role.is_none()
        || role.as_deref() == Some("AXSecureTextField")
        || subrole.as_deref() == Some("AXSecureTextField")
    {
        return Some(Err(crate::selection::SelectionError::ReadFailed));
    }
    let Some(name) = cf_string("AXSelectedText") else {
        return Some(Err(crate::selection::SelectionError::ReadFailed));
    };
    let mut value: CfTypeRef = std::ptr::null();
    let status =
        unsafe { AXUIElementCopyAttributeValue(focused.as_ptr(), name.as_ptr(), &mut value) };
    let value = Owned::new(value);
    match selection_attribute_allows_copy(status) {
        Ok(true) => return None,
        Ok(false) => {}
        Err(()) => return Some(Err(crate::selection::SelectionError::ReadFailed)),
    }
    let text = value.as_ref().and_then(string_value);
    Some(
        text.map(|text| (!text.trim().is_empty()).then_some(text))
            .ok_or(crate::selection::SelectionError::ReadFailed),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn output_identity_does_not_require_direct_axvalue_writes() {
        let source = include_str!("macos.rs");
        let identity = source
            .split("pub(crate) fn focused_field_identity(")
            .nth(1)
            .unwrap()
            .split("pub(crate) fn focused_field_has_selected_range(")
            .next()
            .unwrap();
        assert!(!identity.contains("is_settable("));
        assert!(!identity.contains("\"AXValue\""));
        assert!(identity.contains("AXSecureTextField"));
        assert!(identity.contains("AXRole"));
    }

    #[test]
    fn selection_no_value_is_not_permission_to_simulate_copy() {
        assert_eq!(super::selection_attribute_allows_copy(-25205), Ok(true));
        assert_eq!(super::selection_attribute_allows_copy(0), Ok(false));
        for status in [-25212, -25204, -25201, -25211] {
            assert!(super::selection_attribute_allows_copy(status).is_err());
        }
    }

    #[test]
    fn null_owned_resource_is_rejected_without_running_its_destructor() {
        const CHILD_MARKER: &str = "OPENTYPELESS_NULL_CF_RESOURCE_TEST";
        if std::env::var(CHILD_MARKER).as_deref() == Ok("1") {
            assert!(super::Owned::new(std::ptr::null()).is_none());
            return;
        }
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "edit_learning::macos::tests::null_owned_resource_is_rejected_without_running_its_destructor",
                "--nocapture",
            ])
            .env(CHILD_MARKER, "1")
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "null resource handling terminated the subprocess: {:?}\n{}",
            child.status,
            String::from_utf8_lossy(&child.stderr)
        );
    }

    #[test]
    fn valid_owned_resource_keeps_its_value_until_drop() {
        let value = super::cf_string("synthetic resource").unwrap();
        assert_eq!(
            super::string_value(&value).as_deref(),
            Some("synthetic resource")
        );
    }

    #[test]
    fn missing_accessibility_attribute_does_not_construct_an_owned_resource() {
        let element = super::Owned::new(unsafe { super::AXUIElementCreateSystemWide() }).unwrap();
        assert!(
            super::copy_attribute(element.as_ptr(), "OpenTypelessSyntheticMissingAttribute")
                .is_none()
        );
    }

    #[test]
    fn repeated_missing_resources_preserve_valid_resource_ownership() {
        for _attempt in 0..1000 {
            assert!(super::Owned::new(std::ptr::null()).is_none());
            let value = super::cf_string("synthetic resource").unwrap();
            assert_eq!(
                super::string_value(&value).as_deref(),
                Some("synthetic resource")
            );
        }
    }

    #[test]
    fn optional_subrole_absence_does_not_hide_a_communication_failure() {
        assert_eq!(super::optional_subrole_status(-25205), Ok(false));
        assert_eq!(super::optional_subrole_status(-25212), Ok(false));
        assert_eq!(super::optional_subrole_status(0), Ok(true));
        for status in [-25204, -25201, -25211] {
            assert!(super::optional_subrole_status(status).is_err());
        }
    }

    #[test]
    fn protected_or_unconfirmed_fields_never_read_their_text() {
        for (role, subrole, editable) in [
            (Some("AXTextField"), Some("AXSecureTextField"), true),
            (Some("AXSecureTextField"), None, true),
            (None, None, true),
            (Some("AXUnknown"), None, true),
            (Some("AXTextArea"), None, false),
        ] {
            let read = std::cell::Cell::new(false);
            let snapshot = super::snapshot_from_metadata((42, 7), role, subrole, editable, || {
                read.set(true);
                Some("Text that must not be read".into())
            });
            assert!(!read.get());
            if let Some(snapshot) = snapshot {
                assert!(snapshot.value.is_empty());
                assert!(!snapshot.editable);
            }
        }
    }

    #[test]
    fn confirmed_editable_field_reads_its_text_once() {
        let reads = std::cell::Cell::new(0);
        let snapshot =
            super::snapshot_from_metadata((42, 7), Some("AXTextArea"), None, true, || {
                reads.set(reads.get() + 1);
                Some("Ordinary dictation".into())
            })
            .unwrap();
        assert_eq!(reads.get(), 1);
        assert_eq!(snapshot.value, "Ordinary dictation");
        assert!(snapshot.editable);
        assert!(!snapshot.secure);
    }

    #[test]
    fn learning_requires_a_known_text_role_and_rejects_secure_fields() {
        assert!(!super::allows_learning_role(None, None));
        assert!(!super::allows_learning_role(Some("AXUnknown"), None));
        assert!(!super::allows_learning_role(
            Some("AXTextField"),
            Some("AXSecureTextField")
        ));
        assert!(!super::allows_learning_role(
            Some("AXSecureTextField"),
            None
        ));
        for role in ["AXTextField", "AXTextArea", "AXComboBox"] {
            assert!(super::allows_learning_role(Some(role), None));
        }
    }
}
