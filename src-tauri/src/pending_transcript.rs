use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, Window};

#[derive(Clone, Serialize)]
struct Transcript {
    id: u64,
    text: String,
    #[serde(skip)]
    history_id: Option<i64>,
}

#[derive(Default)]
struct State {
    next_id: u64,
    queue: VecDeque<(AppHandle, Transcript)>,
    pressed: Option<(u64, String)>,
    inserting: bool,
}

static STATE: Mutex<State> = Mutex::new(State {
    next_id: 0,
    queue: VecDeque::new(),
    pressed: None,
    inserting: false,
});

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|error| error.into_inner())
}

fn show(app: &AppHandle, transcript: Option<&Transcript>) {
    let _ = app.emit_to("capsule", "transcript:pending", transcript);
    crate::escape_cancel::on_pending_transcript_changed(app, transcript.is_some());
}

pub(crate) fn queue(app: &AppHandle, text: &str, history_id: Option<i64>) {
    if !cfg!(target_os = "macos") || text.trim().is_empty() {
        return;
    }
    let mut state = state();
    state.next_id += 1;
    let transcript = Transcript {
        id: state.next_id,
        text: text.to_owned(),
        history_id,
    };
    if state.queue.is_empty() {
        show(app, Some(&transcript));
    }
    state.queue.push_back((app.clone(), transcript));
}

fn discard(id: Option<u64>) -> bool {
    let mut state = state();
    if !state
        .queue
        .front()
        .is_some_and(|(_, item)| id.is_none_or(|id| id == item.id))
    {
        return false;
    }
    if let Some((app, _)) = state.queue.pop_front() {
        show(&app, state.queue.front().map(|(_, item)| item));
    }
    true
}

pub(crate) fn discard_on_escape() -> bool {
    discard(None)
}

#[tauri::command]
pub(crate) fn dismiss_pending_transcript<R: tauri::Runtime>(
    window: Window<R>,
    id: u64,
) -> Result<(), String> {
    if window.label() != "capsule" {
        return Err("Only the capsule can dismiss the pending transcript".into());
    }
    discard(Some(id));
    Ok(())
}

pub(crate) fn handle_dictation_shortcut(binding: &str, pressed: bool) -> bool {
    let mut state = state();
    if pressed {
        if let Some((_, item)) = state.queue.front() {
            state.pressed = Some((item.id, binding.to_owned()));
            return true;
        }
        return false;
    }
    if state
        .pressed
        .as_ref()
        .is_none_or(|(_, owner)| owner != binding)
    {
        return false;
    }
    let (id, _) = state.pressed.take().unwrap();
    if !state.inserting {
        if let Some((app, item)) = state
            .queue
            .front()
            .filter(|(_, item)| item.id == id)
            .cloned()
        {
            state.inserting = true;
            tauri::async_runtime::spawn(retry(app, item));
        }
    }
    true
}

async fn retry(app: AppHandle, item: Transcript) {
    use crate::app_detector::cache::TargetObservation;
    use crate::output::{self, InsertStatus, InsertionStrategy};

    let detector = app
        .state::<crate::app_detector::ContextDetectorHandle>()
        .inner()
        .clone();
    let active_id = item.id;
    let mut revision_target = None;
    let result = if let Some(target) = detector.capture_current_output_target() {
        if item.history_id.is_some() {
            revision_target = crate::transcript_revisions::CaptureTarget::from_output(&target);
        }
        let strategy = output::strategy_for_target(InsertionStrategy::Keyboard, &target);
        let guard = Arc::new(move || {
            let current = state()
                .queue
                .front()
                .is_some_and(|(_, item)| item.id == active_id);
            current && detector.observe_output_target_now(&target) == TargetObservation::Matched
        });
        if strategy == InsertionStrategy::ClipboardPaste {
            output::output_with_guard(
                &app,
                &item.text,
                strategy,
                output::clipboard::ClipboardOutputOptions::default(),
                output::windows_sendinput::WindowsSendInputOptions::default(),
                output::OutputGuards {
                    insert: guard,
                    copy: Arc::new(|| false),
                },
            )
            .await
            .ok()
            .map(|outcome| outcome.insert_result)
        } else {
            output::output_stream_chunk_with_guard(
                &app,
                &item.text,
                strategy,
                output::windows_sendinput::WindowsSendInputOptions::default(),
                guard,
            )
            .await
            .ok()
        }
    } else {
        None
    };

    let mut state = state();
    state.inserting = false;
    let Some((_, current)) = state
        .queue
        .front_mut()
        .filter(|(_, current)| current.id == item.id)
    else {
        return;
    };
    match result {
        Some(result) if result.status == InsertStatus::Inserted => {
            state.queue.pop_front();
            show(&app, state.queue.front().map(|(_, item)| item));
            drop(state);
            if let (Some(id), Some(target)) = (item.history_id, revision_target) {
                crate::transcript_revisions::register(&app, id, &item.text, target);
            }
        }
        Some(result) if result.status == InsertStatus::PartiallyInserted => {
            current.history_id = None;
            current.text = current.text.chars().skip(result.chars_inserted).collect();
            show(&app, Some(current));
        }
        _ => {}
    }
}
