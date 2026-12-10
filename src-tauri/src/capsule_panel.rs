use tauri::{AppHandle, Manager, Runtime, WebviewWindow};
use tauri_nspanel::{objc2_app_kit::NSWindowStyleMask, tauri_panel, ManagerExt, WebviewWindowExt};

tauri_panel! {
    panel!(OpenTypelessCapsulePanel {
        config: {
            can_become_key_window: false,
            can_become_main_window: false,
            hides_on_deactivate: false
        }
    })
}

pub(crate) fn configure(app: &AppHandle) -> anyhow::Result<()> {
    let window = app
        .get_webview_window("capsule")
        .ok_or_else(|| anyhow::anyhow!("Capsule window unavailable"))?;
    let panel = window.to_panel::<OpenTypelessCapsulePanel>()?;
    panel.add_style_mask(NSWindowStyleMask::NonactivatingPanel)?;
    Ok(())
}

pub(crate) async fn set_visible<R: Runtime>(
    window: WebviewWindow<R>,
    visible: bool,
) -> Result<(), String> {
    let app = window.app_handle().clone();
    let (send, receive) = tokio::sync::oneshot::channel();
    window
        .run_on_main_thread(move || {
            let result = app.get_webview_panel("capsule").map(|panel| {
                if visible {
                    panel.show();
                } else {
                    panel.hide();
                }
            });
            let _ = send.send(result);
        })
        .map_err(|error| error.to_string())?;
    receive
        .await
        .map_err(|error| error.to_string())?
        .map_err(|_| "Capsule panel unavailable".to_string())
}
