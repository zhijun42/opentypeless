use std::{fs, io::Read, path::PathBuf, time::SystemTime};

use serde::Deserialize;

pub(crate) const BUNDLE_ID: &str = "com.sublimetext.4";

#[derive(Deserialize)]
struct EditorFocus {
    pid: u32,
    view: Option<u64>,
    updated_ms: u128,
}

impl EditorFocus {
    fn field(&self, pid: u32, now_ms: u128) -> Option<u64> {
        if self.pid != pid || now_ms.checked_sub(self.updated_ms)? > 2_500 {
            return None;
        }
        self.view.filter(|view| *view > 0)
    }
}

pub(crate) fn focused_editor(pid: u32) -> Option<u64> {
    let path = PathBuf::from(std::env::var_os("HOME")?)
        .join("Library/Caches/com.opentypeless.app/sublime-focus/editor.json");
    let file_type = fs::symlink_metadata(&path).ok()?.file_type();
    if !file_type.is_file() {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let focus: EditorFocus = serde_json::from_reader(file.take(1024)).ok()?;
    let now_ms = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()?
        .as_millis();
    focus.field(pid, now_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_a_recent_editor_for_the_foreground_sublime_process() {
        let mut binding = EditorFocus {
            pid: 42,
            view: Some(7),
            updated_ms: 1000,
        };
        assert_eq!(binding.field(42, 2000), Some(7));
        assert_eq!(binding.field(43, 2000), None);
        assert_eq!(binding.field(42, 4000), None);
        assert_eq!(binding.field(42, 999), None);
        binding.view = None;
        assert_eq!(binding.field(42, 2000), None);
    }
}
