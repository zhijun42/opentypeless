use std::{
    cell::Cell,
    collections::HashMap,
    ffi::c_void,
    ops::Range,
    sync::{mpsc, Mutex},
    time::{Duration, Instant},
};

use tauri::{AppHandle, Emitter, Manager};

use crate::{
    app_detector::types::TargetAppGuard,
    edit_learning::macos::{focused_revision_context, RevisionField},
    native_hotkey::{
        CFMachPortCreateRunLoopSource, CFRelease, CFRunLoopAddSource, CFRunLoopGetCurrent,
        CGEventGetFlags, CGEventGetIntegerValueField, CGEventTapEnable, CfMachPortRef,
        CfRunLoopRef, CfRunLoopSourceRef, CfStringRef, CgEventTapCallBack,
    },
    output::event_identity::{is_owned_keyboard_output, CgEventRef},
    storage::{ConfigManager, HistoryStore},
};

use super::adjusted_span;

const DRAFT_TTL: Duration = Duration::from_secs(120);
const DOCUMENT_TTL: Duration = Duration::from_secs(30 * 60);
const SUBMIT_WINDOW: Duration = Duration::from_millis(1_000);
const DRAFT_ATTACH_WINDOW: Duration = Duration::from_secs(2);
const RECENT_INPUT_WINDOW: Duration = Duration::from_millis(600);
const DRAFT_POLL_SECONDS: f64 = 0.045;
const IDLE_POLL_SECONDS: f64 = 0.250;
const ANCHOR_CHARS: usize = 24;
const DOCUMENT_CONTEXT_UTF16: usize = 200;
const MAX_DOCUMENT_CLIP_UTF16: usize = 2_048;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Editor {
    Codex,
    Document,
}

#[derive(Clone, Debug)]
pub(crate) struct CaptureTarget {
    pid: i32,
    identity: u64,
    editor: Editor,
}

impl CaptureTarget {
    pub(crate) fn from_output(target: &TargetAppGuard) -> Option<Self> {
        let editor = match target
            .native_identity
            .as_deref()?
            .to_ascii_lowercase()
            .as_str()
        {
            "com.openai.codex" => Editor::Codex,
            "notion.id" | "abnerworks.typora" => Editor::Document,
            _ => return None,
        };
        Some(Self {
            editor,
            pid: target.process_id?.try_into().ok()?,
            identity: target.focused_field?,
        })
    }
}

#[derive(Default)]
pub(crate) struct RevisionWatchers(Mutex<HashMap<i32, mpsc::Sender<Clip>>>);

struct Clip {
    id: i64,
    inserted: String,
    identity: u64,
}

pub(crate) fn register(app: &AppHandle, id: i64, inserted: &str, target: CaptureTarget) {
    if inserted.trim().is_empty() || !history_enabled(app) {
        return;
    }
    let state = app.state::<RevisionWatchers>();
    let Ok(mut watchers) = state.0.lock() else {
        return;
    };
    let mut clip = Clip {
        id,
        inserted: inserted.to_owned(),
        identity: target.identity,
    };
    tracing::debug!(history_id = id, editor = ?target.editor, "Tracking transcript revision after insertion");
    if let Some(sender) = watchers.get(&target.pid) {
        match sender.send(clip) {
            Ok(()) => return,
            Err(error) => clip = error.0,
        }
    }
    let (sender, receiver) = mpsc::channel();
    let pid = target.pid;
    watchers.insert(pid, sender);
    let app = app.clone();
    if let Err(error) = std::thread::Builder::new()
        .name("transcript-revision".into())
        .spawn(move || {
            let mut clip = clip;
            loop {
                run(&app, &target, clip, &receiver);
                let state = app.state::<RevisionWatchers>();
                let Ok(mut watchers) = state.0.lock() else {
                    return;
                };
                match receiver.try_recv() {
                    Ok(next) => clip = next,
                    Err(_) => {
                        watchers.remove(&pid);
                        return;
                    }
                }
            }
        })
    {
        watchers.remove(&pid);
        tracing::warn!("Could not start transcript revision watcher: {error}");
    }
}

fn history_enabled(app: &AppHandle) -> bool {
    app.state::<ConfigManager>()
        .with_current_history_privacy(|current| {
            Ok(current.is_some_and(|(policy, _)| policy.enabled))
        })
        .ok()
        == Some(true)
}

fn persist<'a>(
    app: &AppHandle,
    editor: Editor,
    text: &str,
    status: &str,
    clips: impl IntoIterator<Item = (i64, Option<&'a str>)>,
) {
    let storage = app.state::<HistoryStore>();
    let result = app
        .state::<ConfigManager>()
        .with_current_history_privacy(|current| {
            if !current.is_some_and(|(policy, _)| policy.enabled) {
                return Ok(false);
            }
            storage.save_transcript_revision(text, status, clips, editor == Editor::Document)
        });
    match result {
        Ok(true) => {
            let _ = app.emit("history:changed", ());
        }
        Err(error) => tracing::warn!("Could not save transcript revision: {error}"),
        _ => {}
    }
}

fn run(app: &AppHandle, target: &CaptureTarget, clip: Clip, incoming: &mpsc::Receiver<Clip>) {
    let event = Cell::new(None);
    let tap = EventTap::for_process(target.pid, &event);
    if tap.is_none() {
        tracing::warn!("Transcript revision event tap unavailable for this editor");
        if target.editor == Editor::Document {
            return;
        }
    }
    let mut next = Some(clip);
    let mut draft: Option<Draft> = None;
    let mut tracked_field: Option<RevisionField> = None;
    let mut document = None;
    let mut deadline = Instant::now()
        + match target.editor {
            Editor::Codex => DRAFT_ATTACH_WINDOW,
            Editor::Document => DOCUMENT_TTL,
        };
    let mut submit = None;
    let mut paused = false;
    let mut recent_input_until = Instant::now() + RECENT_INPUT_WINDOW;
    loop {
        if Instant::now() >= deadline || !history_enabled(app) {
            if let Some(clip) = next.as_ref() {
                tracing::debug!(
                    history_id = clip.id,
                    "Could not attach the transcript to the focused editor"
                );
            }
            return;
        }
        let key = event.take();
        if target.editor == Editor::Codex || next.is_some() || key == Some(Key::SaveFragment) {
            let (window, field) = match focused_revision_context(target.pid) {
                Some((window, field)) => (Some(window), field),
                None => (None, None),
            };
            match target.editor {
                Editor::Codex => {
                    let current_field =
                        field
                            .as_ref()
                            .zip(draft.as_ref())
                            .is_some_and(|(field, draft)| {
                                field.identity == draft.identity && field.window == draft.window
                            });
                    if key == Some(Key::Return) && draft.is_some() && (!paused || current_field) {
                        submit = Some(Instant::now() + SUBMIT_WINDOW);
                    }
                    submit = submit.filter(|&expires| Instant::now() < expires);
                    let pending = submit.is_some();
                    paused = field.is_none();
                    if pending && !current_field {
                        // The composer may lose focus as the app renders the sent message.
                        let observation = tracked_field
                            .as_ref()
                            .filter(|composer| window == Some(composer.window))
                            .and_then(|composer| Some((composer, composer.composer()?)));
                        if let Some((current, (composer, text))) = draft.as_mut().zip(observation) {
                            if current.observe(composer.window, composer.identity, &text, true)
                                == DraftObservation::Cleared
                            {
                                persist_pending(app, current);
                                draft = None;
                                tracked_field = None;
                                submit = None;
                            }
                        }
                    }
                    if let Some(field) = field {
                        let known_field = current_field;
                        let pending = submit.is_some();
                        let new_field = !known_field
                            && (pending
                                || next
                                    .as_ref()
                                    .is_some_and(|clip| clip.identity == field.identity))
                            && (field.multiline || field.is_codex_web_content());
                        if let Some(text) = (known_field || new_field)
                            .then(|| field.composer())
                            .flatten()
                        {
                            if let Some(current) = draft.as_mut() {
                                match current.observe(field.window, field.identity, &text, pending)
                                {
                                    DraftObservation::Continue => {}
                                    DraftObservation::Finished => {
                                        draft = None;
                                        tracked_field = None;
                                        submit = None;
                                    }
                                    DraftObservation::Cleared => {
                                        persist_pending(app, current);
                                        draft = None;
                                        tracked_field = None;
                                        submit = None;
                                    }
                                }
                            }
                            if let Some(clip) =
                                next.as_ref().filter(|clip| clip.identity == field.identity)
                            {
                                if draft.as_ref().is_some_and(|current| {
                                    current.identity != field.identity
                                        || current.window != field.window
                                }) {
                                    draft = None;
                                    tracked_field = None;
                                    submit = None;
                                }
                                let current =
                                    draft.get_or_insert_with(|| Draft::new(&field, text.clone()));
                                if current.add(&field, clip) {
                                    tracing::debug!(
                                        history_id = clip.id,
                                        "Attached transcript to the Codex draft"
                                    );
                                    next = None;
                                    tracked_field = Some(field);
                                    deadline = Instant::now() + DRAFT_TTL;
                                }
                            }
                        } else if !known_field && !pending && next.is_none() {
                            draft = None;
                            tracked_field = None;
                        }
                    }
                }
                Editor::Document => {
                    if let Some((clip, field)) = next.take().zip(field.as_ref()) {
                        if clip.identity == field.identity {
                            document = Some(Document::new(field, clip));
                            deadline = Instant::now() + DOCUMENT_TTL;
                        }
                    }
                    if key == Some(Key::SaveFragment) {
                        if let Some((document, field)) = document.as_ref().zip(field) {
                            if let Some(text) = document.fragment(&field) {
                                persist(
                                    app,
                                    Editor::Document,
                                    &text,
                                    "manual",
                                    [(document.id, Some(text.as_str()))],
                                );
                            }
                        }
                    }
                }
            }
        }
        if next.is_none()
            && draft.as_ref().is_none_or(|draft| draft.clips.is_empty())
            && document.is_none()
        {
            return;
        }
        // The tap wakes the worker on key activity even when its idle timeout is longer.
        let polling_interval = if target.editor == Editor::Codex
            && !paused
            && (Instant::now() < recent_input_until || submit.is_some())
        {
            DRAFT_POLL_SECONDS
        } else {
            IDLE_POLL_SECONDS
        };
        if let Some(tap) = &tap {
            if tap.wait(polling_interval) {
                recent_input_until = Instant::now() + RECENT_INPUT_WINDOW;
            }
        } else {
            std::thread::sleep(Duration::from_secs_f64(polling_interval));
        }
        if let Ok(clip) = incoming.try_recv() {
            next = Some(clip);
            recent_input_until = Instant::now() + RECENT_INPUT_WINDOW;
        }
    }
}

struct Draft {
    identity: u64,
    window: usize,
    text: String,
    clips: Vec<(i64, Option<Range<usize>>)>,
    changed: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum DraftObservation {
    Continue,
    Finished,
    Cleared,
}

impl Draft {
    fn new(field: &RevisionField, text: String) -> Self {
        Self {
            window: field.window,
            identity: field.identity,
            text,
            clips: Vec::new(),
            changed: false,
        }
    }

    fn add(&mut self, field: &RevisionField, clip: &Clip) -> bool {
        let span = locate_insertion(&self.text, &clip.inserted, field.caret());
        if span.is_none() {
            return false;
        }
        self.clips.push((clip.id, span));
        true
    }

    fn observe(
        &mut self,
        window: usize,
        identity: u64,
        text: &str,
        pending: bool,
    ) -> DraftObservation {
        if self.window != window {
            return DraftObservation::Finished;
        }
        if text
            .chars()
            .all(|ch| ch.is_whitespace() || matches!(ch, '\u{200b}' | '\u{feff}'))
        {
            let same_field_cleared_after_edit = identity == self.identity && self.changed;
            return if !self.clips.is_empty() && (pending || same_field_cleared_after_edit) {
                DraftObservation::Cleared
            } else {
                DraftObservation::Finished
            };
        }
        if self.identity != identity {
            return if pending {
                DraftObservation::Continue
            } else {
                DraftObservation::Finished
            };
        }
        if self.text != text {
            for (_, span) in &mut self.clips {
                *span = span
                    .take()
                    .and_then(|span| adjusted_span(span, &self.text, text));
            }
            self.text = text.to_owned();
            self.changed = true;
        }
        DraftObservation::Continue
    }
}

fn persist_pending(app: &AppHandle, draft: &Draft) {
    // A cleared composer is only a candidate signal without a submission callback.
    persist(
        app,
        Editor::Codex,
        &draft.text,
        "pending",
        draft.clips.iter().map(|(id, span)| {
            (
                *id,
                span.as_ref().and_then(|span| draft.text.get(span.clone())),
            )
        }),
    );
}

fn locate_insertion(
    text: &str,
    inserted: &str,
    caret_utf16: Option<usize>,
) -> Option<Range<usize>> {
    if let Some(caret) = caret_utf16.and_then(|index| utf16_offset(text, index)) {
        if text[..caret].ends_with(inserted) {
            return Some(caret - inserted.len()..caret);
        }
    }
    let mut matches = text.match_indices(inserted);
    let (start, _) = matches.next()?;
    matches
        .next()
        .is_none()
        .then_some(start..start + inserted.len())
}

fn utf16_offset(text: &str, index: usize) -> Option<usize> {
    let mut units = 0;
    for (offset, ch) in text.char_indices() {
        if units == index {
            return Some(offset);
        }
        units += ch.len_utf16();
    }
    (units == index).then_some(text.len())
}

struct Document {
    id: i64,
    window: usize,
    identity: u64,
    anchors: Option<(String, String)>,
}

impl Document {
    fn new(field: &RevisionField, clip: Clip) -> Self {
        let length = clip.inserted.encode_utf16().count();
        let anchors = (length <= MAX_DOCUMENT_CLIP_UTF16)
            .then(|| {
                let (text, caret) =
                    field.near_caret(length + DOCUMENT_CONTEXT_UTF16, DOCUMENT_CONTEXT_UTF16)?;
                let span = locate_insertion(&text, &clip.inserted, Some(caret))?;
                let left: String = text[..span.start]
                    .chars()
                    .rev()
                    .take(ANCHOR_CHARS)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                let right: String = text[span.end..].chars().take(ANCHOR_CHARS).collect();
                (!left.is_empty() && !right.is_empty()).then_some((left, right))
            })
            .flatten();
        Self {
            id: clip.id,
            window: field.window,
            identity: field.identity,
            anchors,
        }
    }

    fn fragment(&self, field: &RevisionField) -> Option<String> {
        if self.window != field.window || self.identity != field.identity {
            return None;
        }
        if let Some(text) = field.selected_fragment() {
            return Some(text);
        }
        let (left, right) = self.anchors.as_ref()?;
        let radius = MAX_DOCUMENT_CLIP_UTF16 + DOCUMENT_CONTEXT_UTF16;
        let (text, caret) = field.near_caret(radius, radius)?;
        let fragment = anchored_fragment(&text, caret, left, right)?;
        (!fragment.trim().is_empty() && fragment.encode_utf16().count() <= MAX_DOCUMENT_CLIP_UTF16)
            .then(|| fragment.to_owned())
    }
}

fn anchored_fragment<'a>(
    text: &'a str,
    caret_utf16: usize,
    left: &str,
    right: &str,
) -> Option<&'a str> {
    let left_end = locate_insertion(text, left, None)?.end;
    let right_start = locate_insertion(text, right, None)?.start;
    let caret = utf16_offset(text, caret_utf16)?;
    (left_end..=right_start)
        .contains(&caret)
        .then(|| &text[left_end..right_start])
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventTapCreateForPid(
        pid: i32,
        place: u32,
        options: u32,
        events: u64,
        callback: CgEventTapCallBack,
        context: *mut c_void,
    ) -> CfMachPortRef;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRunLoopRemoveSource(runloop: CfRunLoopRef, source: CfRunLoopSourceRef, mode: CfStringRef);
    fn CFRunLoopRunInMode(mode: CfStringRef, seconds: f64, return_after_source: u8) -> i32;
    static kCFRunLoopDefaultMode: CfStringRef;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Key {
    Return,
    SaveFragment,
}

struct EventTap<'a> {
    tap: CfMachPortRef,
    source: CfRunLoopSourceRef,
    _event: &'a Cell<Option<Key>>,
}

const KEY_DOWN: u32 = 10;
const AUTOREPEAT: u32 = 8;
const KEYCODE: u32 = 9;
const RETURN: i64 = 36;
const NUMPAD_ENTER: i64 = 76;
const R: i64 = 15;
const SHIFT: u64 = 1 << 17;
const CONTROL: u64 = 1 << 18;
const OPTION: u64 = 1 << 19;
const COMMAND: u64 = 1 << 20;

fn revision_key(keycode: i64, flags: u64) -> Option<Key> {
    let modifiers = flags & (SHIFT | CONTROL | OPTION | COMMAND);
    match keycode {
        RETURN | NUMPAD_ENTER if modifiers != SHIFT => Some(Key::Return),
        R if modifiers == COMMAND | OPTION | SHIFT => Some(Key::SaveFragment),
        _ => None,
    }
}

extern "C" fn on_key(
    _: *mut c_void,
    kind: u32,
    event: CgEventRef,
    context: *mut c_void,
) -> CgEventRef {
    if kind == KEY_DOWN
        && !event.is_null()
        && unsafe { CGEventGetIntegerValueField(event, AUTOREPEAT) } == 0
        && !is_owned_keyboard_output(unsafe { CGEventGetIntegerValueField(event, 42) }, unsafe {
            CGEventGetIntegerValueField(event, 41)
        })
    {
        let keycode = unsafe { CGEventGetIntegerValueField(event, KEYCODE) };
        let flags = unsafe { CGEventGetFlags(event) };
        if let Some(key) = revision_key(keycode, flags) {
            unsafe { &*context.cast::<Cell<Option<Key>>>() }.set(Some(key));
        }
    }
    event
}

impl<'a> EventTap<'a> {
    fn for_process(pid: i32, event: &'a Cell<Option<Key>>) -> Option<Self> {
        // A process-targeted, listen-only tap never intercepts Enter or key events in other apps.
        let tap = unsafe {
            CGEventTapCreateForPid(
                pid,
                0,
                1,
                1 << KEY_DOWN,
                on_key,
                (event as *const Cell<Option<Key>>).cast_mut().cast(),
            )
        };
        if tap.is_null() {
            return None;
        }
        let source = unsafe { CFMachPortCreateRunLoopSource(std::ptr::null(), tap, 0) };
        if source.is_null() {
            unsafe { CFRelease(tap.cast()) };
            return None;
        }
        unsafe {
            CFRunLoopAddSource(CFRunLoopGetCurrent(), source, kCFRunLoopDefaultMode);
            CGEventTapEnable(tap, true);
        }
        Some(Self {
            tap,
            source,
            _event: event,
        })
    }

    fn wait(&self, seconds: f64) -> bool {
        const HANDLED_SOURCE: i32 = 4;
        (unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, seconds, 1) }) == HANDLED_SOURCE
    }
}

impl Drop for EventTap<'_> {
    fn drop(&mut self) {
        unsafe {
            CGEventTapEnable(self.tap, false);
            CFRunLoopRemoveSource(CFRunLoopGetCurrent(), self.source, kCFRunLoopDefaultMode);
            CFRelease(self.source.cast());
            CFRelease(self.tap.cast());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tracked_draft() -> Draft {
        let text = "Use clock mode now".to_owned();
        Draft {
            identity: 8,
            window: 5,
            clips: vec![(1, Some(0..text.len()))],
            text,
            changed: false,
        }
    }

    #[test]
    fn transcript_revision_uses_same_field_clear_when_return_event_is_missing() {
        let mut draft = tracked_draft();
        assert_eq!(
            draft.observe(5, 8, "Use Claude mode now", false),
            DraftObservation::Continue
        );
        assert_eq!(draft.observe(5, 8, "", false), DraftObservation::Cleared);
        assert_eq!(draft.text, "Use Claude mode now");
        assert_eq!(draft.observe(5, 18, "", false), DraftObservation::Finished);
        assert_eq!(draft.observe(15, 8, "", true), DraftObservation::Finished);
        assert_eq!(
            tracked_draft().observe(5, 8, "", false),
            DraftObservation::Finished
        );
    }

    #[test]
    fn transcript_revision_keeps_latest_draft_when_return_replaces_the_editor() {
        let mut draft = tracked_draft();
        assert_eq!(
            draft.observe(5, 8, "Use Claude mode now", true),
            DraftObservation::Continue
        );
        assert_eq!(
            draft.observe(5, 9, "different focused text", true),
            DraftObservation::Continue
        );
        assert_eq!(
            draft.observe(5, 10, "\u{200b}", true),
            DraftObservation::Cleared
        );
        assert_eq!(draft.text, "Use Claude mode now");
    }

    #[test]
    fn only_observes_return_candidates_and_the_explicit_document_shortcut() {
        assert!(revision_key(RETURN, SHIFT).is_none());
        assert!(revision_key(R, COMMAND).is_none());
        assert!(revision_key(RETURN, 0) == Some(Key::Return));
        assert!(revision_key(NUMPAD_ENTER, COMMAND) == Some(Key::Return));
        assert!(revision_key(R, COMMAND | OPTION | SHIFT) == Some(Key::SaveFragment));
    }

    #[test]
    fn insertion_and_document_ranges_respect_utf16_and_require_unique_anchors() {
        let text = "🙂test，test";
        assert_eq!(locate_insertion(text, "test", None), None);
        assert_eq!(locate_insertion(text, "test", Some(6)), Some(4..8));
        assert_eq!(
            anchored_fragment("左🙂修订右", 4, "左", "右"),
            Some("🙂修订")
        );
        assert_eq!(anchored_fragment("左左右", 2, "左", "右"), None);
        assert_eq!(anchored_fragment("左修订右", 4, "左", "右"), None);
    }
}
