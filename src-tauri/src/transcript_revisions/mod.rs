#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "macos")]
pub(crate) use macos::{register, CaptureTarget, RevisionWatchers};

#[cfg(not(target_os = "macos"))]
#[derive(Clone, Debug)]
pub(crate) struct CaptureTarget;

#[cfg(not(target_os = "macos"))]
impl CaptureTarget {
    pub(crate) fn from_output(_: &crate::app_detector::types::TargetAppGuard) -> Option<Self> {
        None
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn register(_: &tauri::AppHandle, _: i64, _: &str, _: CaptureTarget) {}

fn changed_ranges(before: &str, after: &str) -> (std::ops::Range<usize>, std::ops::Range<usize>) {
    let start = before
        .chars()
        .zip(after.chars())
        .take_while(|(a, b)| a == b)
        .map(|(ch, _)| ch.len_utf8())
        .sum::<usize>();
    let suffix = before[start..]
        .chars()
        .rev()
        .zip(after[start..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(ch, _)| ch.len_utf8())
        .sum::<usize>();
    (start..before.len() - suffix, start..after.len() - suffix)
}

pub(crate) fn term_change<'a>(before: &'a str, after: &'a str) -> Option<(&'a str, &'a str)> {
    let (old, new) = changed_ranges(before, after);
    if old.is_empty() && new.is_empty() {
        return None;
    }
    if old.len() == before.len()
        && new.len() == after.len()
        && before.chars().count().max(after.chars().count()) > 8
    {
        return None;
    }
    fn term(text: &str, range: std::ops::Range<usize>) -> &str {
        let prefix = text[..range.start]
            .chars()
            .rev()
            .take_while(char::is_ascii_alphanumeric)
            .count();
        let suffix = text[range.end..]
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .count();
        text[range.start - prefix..range.end + suffix].trim()
    }
    let before = term(before, old);
    let after = term(after, new);
    let small_term = |text: &str| {
        !text.is_empty()
            && text.chars().count() <= 24
            && text.split_whitespace().count() <= 3
            && text
                .chars()
                .all(|ch| ch.is_alphanumeric() || ch == ' ' || matches!(ch, '-' | '_'))
    };
    if !small_term(before) || !small_term(after) || before.eq_ignore_ascii_case(after) {
        return None;
    }
    Some((before, after))
}

#[cfg(any(target_os = "macos", test))]
fn adjusted_span(
    span: std::ops::Range<usize>,
    previous: &str,
    current: &str,
) -> Option<std::ops::Range<usize>> {
    if previous == current {
        return Some(span);
    }
    let (old, new) = changed_ranges(previous, current);
    let shift = |offset: usize| offset - old.len() + new.len();
    if old.end <= span.start {
        Some(shift(span.start)..shift(span.end))
    } else if old.start >= span.end {
        Some(span)
    } else if span.start <= old.start && old.end <= span.end {
        Some(span.start..shift(span.end))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{adjusted_span, term_change};

    #[test]
    fn transcript_revision_settings_follow_history_even_for_legacy_config() {
        for history_enabled in [true, false] {
            let config: crate::storage::AppConfig = serde_json::from_value(serde_json::json!({
                "history_enabled": history_enabled,
                "capture_codex_revisions": false,
                "capture_document_revisions": false,
            }))
            .unwrap();
            assert_eq!(config.history_retention_policy().enabled, history_enabled);
            let saved = serde_json::to_value(config).unwrap();
            assert!(saved.get("capture_codex_revisions").is_none());
            assert!(saved.get("capture_document_revisions").is_none());
        }
    }

    #[test]
    fn counts_only_small_word_replacements() {
        assert_eq!(
            term_change("打开Code S继续", "打开Codex继续"),
            Some(("Code S", "Codex"))
        );
        assert_eq!(term_change("换成Github", "换成GitHub"), None);
        assert_eq!(term_change("好的。", "好的！"), None);
        assert_eq!(term_change("OK。", "OK."), None);
        assert_eq!(
            term_change("之前我想去公司", "我晚上会乘飞机去另一个地方"),
            None
        );
    }

    #[test]
    fn attributes_replacements_within_a_clip_and_ignores_neighbor_typing() {
        let clip = "我用Code S";
        let span = 0..clip.len();
        let added = format!("{clip}处理文档");
        assert_eq!(
            adjusted_span(span.clone(), clip, &added),
            Some(span.clone())
        );
        let changed = format!("前缀{added}");
        let span = adjusted_span(span, &added, &changed).unwrap();
        assert_eq!(&changed[span.clone()], clip);
        let edited = changed.replace("Code S", "Codex");
        let span = adjusted_span(span, &changed, &edited).unwrap();
        assert_eq!(&edited[span.clone()], "我用Codex");
        assert!(adjusted_span(span, &edited, "大改").is_none());
    }
}
