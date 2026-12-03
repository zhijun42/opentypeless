#[derive(Default)]
pub(super) struct Typography {
    previous: Option<char>,
    before_previous: Option<char>,
    spaces: String,
    ticks: usize,
    code_delimiter: Option<usize>,
    url: bool,
    possible_scheme: String,
    separator: Option<Separator>,
}

struct Separator {
    mark: char,
    before: Option<char>,
    converted: bool,
}

impl Separator {
    fn needs_space(&self, next: char, had_space: bool) -> bool {
        if !next.is_alphanumeric() {
            return false;
        }
        if self.converted || had_space || han(next) || self.before.is_some_and(han) {
            return true;
        }
        match self.mark {
            ',' => !(self.before.is_some_and(|ch| ch.is_ascii_digit()) && next.is_ascii_digit()),
            ';' | '!' | '?' => true,
            // A tight period or colon can be part of an identifier, version or time.
            _ => false,
        }
    }
}

impl Typography {
    pub(super) fn push(&mut self, input: &str) -> String {
        let mut output = String::with_capacity(input.len());
        for ch in input.chars() {
            let start_scheme = self.code_delimiter.is_none()
                && self.ticks == 0
                && self.previous.is_some_and(han)
                && !self.spaces.is_empty()
                && matches!(ch, 'h' | 'H');
            if start_scheme || !self.possible_scheme.is_empty() {
                self.possible_scheme.push(ch);
                let probe = self.possible_scheme.to_ascii_lowercase();
                if matches!(probe.as_str(), "http://" | "https://") {
                    self.url = true;
                    output.push_str(&std::mem::take(&mut self.spaces));
                } else if "http://".starts_with(&probe) || "https://".starts_with(&probe) {
                    continue;
                }
                for queued in std::mem::take(&mut self.possible_scheme).chars() {
                    self.push_char(queued, &mut output);
                }
                continue;
            }
            self.push_char(ch, &mut output);
        }
        output
    }

    fn push_char(&mut self, ch: char, output: &mut String) {
        if ch == '`' {
            self.ticks += 1;
            return;
        }
        self.flush_ticks(output);
        if self.code_delimiter.is_none() && matches!(ch, ' ' | '\u{a0}' | '\u{3000}') {
            self.url = false;
            self.spaces.push(ch);
            return;
        }

        if !ch.is_ascii() || ch.is_whitespace() {
            self.url = false;
        } else if self.before_previous == Some(':') && self.previous == Some('/') && ch == '/' {
            self.url = true;
        }
        let plain_text = self.code_delimiter.is_none() && !self.url;
        let previous_is_letter = self.previous.is_some_and(|ch| ch.is_ascii_alphabetic());
        let english_punctuation = (plain_text && previous_is_letter)
            .then(|| match ch {
                '，' | '、' => ',',
                '。' | '．' => '.',
                '：' => ':',
                '；' => ';',
                '！' => '!',
                '？' => '?',
                _ => ch,
            })
            .unwrap_or(ch);
        let joins_scripts = plain_text
            && self.previous.is_some_and(|previous| {
                (han(previous) && ch.is_ascii_alphabetic()) || (previous_is_letter && han(ch))
            });
        if plain_text
            && self
                .separator
                .as_ref()
                .is_some_and(|separator| separator.needs_space(ch, !self.spaces.is_empty()))
        {
            output.push(' ');
        } else if !joins_scripts
            && english_punctuation == ch
            && !(self.separator.is_some() && matches!(ch, '\r' | '\n'))
        {
            output.push_str(&self.spaces);
        }
        self.spaces.clear();
        output.push(english_punctuation);
        self.separator = (plain_text
            && matches!(english_punctuation, ',' | '.' | ':' | ';' | '!' | '?'))
        .then(|| Separator {
            mark: english_punctuation,
            before: self.previous,
            converted: english_punctuation != ch,
        });
        self.before_previous = self.previous;
        self.previous = Some(english_punctuation);
    }

    pub(super) fn finish(&mut self) -> String {
        let mut output = String::new();
        for queued in std::mem::take(&mut self.possible_scheme).chars() {
            self.push_char(queued, &mut output);
        }
        self.flush_ticks(&mut output);
        if self.separator.is_none() {
            output.push_str(&self.spaces);
        }
        self.spaces.clear();
        output
    }

    fn flush_ticks(&mut self, output: &mut String) {
        let ticks = std::mem::take(&mut self.ticks);
        if ticks == 0 {
            return;
        }
        output.push_str(&std::mem::take(&mut self.spaces));
        output.extend(std::iter::repeat_n('`', ticks));
        self.previous = Some('`');
        self.before_previous = None;
        self.separator = None;
        self.url = false;
        self.code_delimiter = match self.code_delimiter {
            None => Some(ticks),
            Some(delimiter) if delimiter == ticks => None,
            current => current,
        };
    }
}

pub(super) fn han(ch: char) -> bool {
    matches!(ch, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{323af}')
}

pub(crate) fn normalize(input: &str) -> String {
    let mut formatting = Typography::default();
    let mut text = formatting.push(input);
    text.push_str(&formatting.finish());
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compacts_mixed_text_and_preserves_english_spaces_and_code() {
        assert_eq!(
            normalize("提交 commit 到 GitHub repo，所以测试 API！速度快。\n\n`echo 中文 A！`"),
            "提交commit到GitHub repo, 所以测试API! 速度快。\n\n`echo 中文 A！`"
        );
        assert_eq!(
            normalize("GitHub   repo。  Next\n    Line"),
            "GitHub   repo. Next\n    Line"
        );
        assert_eq!(
            normalize("我今天在逛GitHub repo,看了一些不错的idea. "),
            "我今天在逛GitHub repo, 看了一些不错的idea."
        );
        assert_eq!(
            normalize("版本v3.11，时间12:30，1,000次，地址 https://example.com/?a=1;mode=test"),
            "版本v3.11，时间12:30，1,000次，地址 https://example.com/?a=1;mode=test"
        );
    }

    #[test]
    fn incremental_and_full_formatting_agree_across_token_boundaries() {
        let chunks = ["同步 ", "API ", "：", " 新", "版 `", "A，", "`。"];
        let mut state = Typography::default();
        let mut streamed = chunks
            .iter()
            .map(|part| state.push(part))
            .collect::<String>();
        streamed.push_str(&state.finish());
        assert_eq!(streamed, normalize(&chunks.concat()));
        assert_eq!(streamed, "同步API: 新版 `A，`。");
    }
}
