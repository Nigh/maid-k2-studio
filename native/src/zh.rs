// Rust adaptation of uezo's K2 Mandarin frontend and tiny-voca-zh. See third-party/tiny-voca/NOTICE.
use anyhow::{Context, Result, ensure};
use regex::{Captures, Regex};
use std::{collections::HashMap, fs, path::Path, sync::LazyLock};
use unicode_normalization::UnicodeNormalization;

// Index order is part of K2's zh/onnx/config.json vocabulary. Tone is in the
// final token; the model's separate stress channel is always zero for Mandarin.
const PUNCT: &[char] = &[',', '.', '?', '!', ';', ':', '"', '\'', '(', ')', '—', '…'];
const INITIALS: &[&str] = &[
    "b", "p", "m", "f", "d", "t", "n", "l", "g", "k", "h", "j", "q", "x", "zh", "ch", "sh", "r",
    "z", "c", "s",
];
const FINALS: &[&str] = &[
    "a", "o", "e", "ai", "ei", "ao", "ou", "an", "en", "ang", "eng", "ong", "er", "i", "ia", "ie",
    "iao", "iu", "ian", "in", "iang", "ing", "iong", "u", "ua", "uo", "uai", "ui", "uan", "un",
    "uang", "ueng", "v", "ve", "van", "vn",
];
const FIRST_INITIAL: usize = 5 + PUNCT.len();
const FIRST_FINAL: usize = FIRST_INITIAL + INITIALS.len();

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Syllable {
    initial: u8,
    final_base: u8,
    tone: u8,
}

impl Syllable {
    // Handles both accented dictionary readings and numbered TSV syllables.
    fn parse(value: &str) -> Option<Self> {
        let mut tone = 5;
        let mut body = String::with_capacity(value.len());
        for c in value.nfd() {
            match c {
                '\u{304}' => tone = 1,
                '\u{301}' => tone = 2,
                '\u{30c}' => tone = 3,
                '\u{300}' => tone = 4,
                '\u{308}' if body.ends_with('u') => {
                    body.pop();
                    body.push('v');
                }
                '1'..='5' => tone = c as u8 - b'0',
                'a'..='z' => body.push(c),
                _ => return None,
            }
        }
        let mut initial = 0;
        let rhyme = match body.as_str() {
            "yi" => "i",
            "ya" => "ia",
            "ye" => "ie",
            "yao" => "iao",
            "you" => "iu",
            "yan" => "ian",
            "yin" => "in",
            "yang" => "iang",
            "ying" => "ing",
            "yong" => "iong",
            "yu" => "v",
            "yue" => "ve",
            "yuan" => "van",
            "yun" => "vn",
            "wu" => "u",
            "wa" => "ua",
            "wo" => "uo",
            "wai" => "uai",
            "wei" => "ui",
            "wan" => "uan",
            "wen" => "un",
            "wang" => "uang",
            "weng" => "ueng",
            s => {
                let len = if s.starts_with("zh") || s.starts_with("ch") || s.starts_with("sh") {
                    2
                } else {
                    1
                };
                let prefix = s.get(..len)?;
                let prefix = if let Some(i) = INITIALS.iter().position(|&p| p == prefix) {
                    initial = (FIRST_INITIAL + i) as u8;
                    prefix
                } else {
                    ""
                };
                match (prefix, &s[prefix.len()..]) {
                    ("j" | "q" | "x", "u") => "v",
                    ("j" | "q" | "x", "ue") => "ve",
                    ("j" | "q" | "x", "uan") => "van",
                    ("j" | "q" | "x", "un") => "vn",
                    (_, "iou") => "iu",
                    (_, "uei") => "ui",
                    (_, "uen") => "un",
                    (_, f) => f,
                }
            }
        };
        let index = FINALS.iter().position(|&f| f == rhyme)?;
        Some(Self {
            initial,
            final_base: (FIRST_FINAL + 5 * index) as u8,
            tone,
        })
    }

    fn emit(self, tokens: &mut Vec<(i64, i64)>) {
        if self.initial != 0 {
            tokens.push((self.initial.into(), 0));
        }
        tokens.push(((self.final_base + self.tone - 1).into(), 0));
    }
}

// The next tone must still be its original value (3-3-3 becomes 2-2-3).
// An unsupported syllable breaks sandhi, even though it emits no phone.
fn sandhi(text: &str, sounds: &mut [Option<Syllable>]) {
    for (i, c) in text
        .chars()
        .enumerate()
        .take(sounds.len().saturating_sub(1))
    {
        let Some(next) = sounds[i + 1] else { continue };
        if let Some(s) = &mut sounds[i] {
            s.tone = match (c, s.tone, next.tone) {
                ('不', 4, 4) | ('一', 1, 4) | (_, 3, 3) => 2,
                ('一', 1, 1..=3) => 4,
                _ => s.tone,
            };
        }
    }
}

const DIGITS: [char; 10] = ['零', '一', '二', '三', '四', '五', '六', '七', '八', '九'];

fn digits(s: &str) -> String {
    s.bytes().map(|d| DIGITS[(d - b'0') as usize]).collect()
}

fn number(s: &str) -> String {
    let (whole, fraction) = s.split_once('.').unwrap_or((s, ""));
    let whole = whole.trim_start_matches('0');
    let mut out = String::new();
    if whole.is_empty() {
        out.push('零');
    } else if whole.len() > 12 {
        out = digits(whole);
    } else {
        // Match k2_zh's four-digit groups, including its inter-group zero rule.
        let join_zero = whole.len() % 4 != 0 && !whole.ends_with("0000");
        for (power, group) in whole.as_bytes().rchunks(4).enumerate().rev() {
            if group.iter().all(|d| *d == b'0') {
                continue;
            }
            let mut zero = join_zero && !out.is_empty();
            let mut started = false;
            for (i, &d) in group.iter().enumerate() {
                if d == b'0' {
                    zero |= started;
                    continue;
                }
                if zero {
                    out.push('零');
                    zero = false;
                }
                let place = group.len() - i - 1;
                if !(out.is_empty() && place == 1 && d == b'1') {
                    out.push(DIGITS[(d - b'0') as usize]);
                }
                out.push_str(["", "十", "百", "千"][place]);
                started = true;
            }
            out.push_str(["", "万", "亿"][power]);
        }
    }
    if !fraction.is_empty() {
        out.push('点');
        out.push_str(&digits(fraction));
    }
    out
}

fn normalize(text: &str) -> String {
    static MARKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\.{3,}|-{2,}|\s-\s").unwrap());
    static PERCENT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"([0-9]+(?:\.[0-9]+)?)\s*%").unwrap());
    static YEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([0-9]{4})\s*年").unwrap());
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9]+(?:\.[0-9]+)?").unwrap());
    let folded: String = text
        .nfkc()
        .map(|c| match c {
            '‘' | '’' | '‚' | '‛' | '`' | '´' => '\'',
            '“' | '”' | '„' | '‟' | '«' | '»' => '"',
            '–' | '―' | '〜' | '·' => '—',
            '【' | '《' | '「' | '『' => '(',
            '】' | '》' | '」' | '』' => ')',
            '。' => '.',
            '、' => ',',
            other => other,
        })
        .collect();
    let text = MARKS.replace_all(
        &folded,
        |m: &Captures<'_>| {
            if m[0].starts_with('.') { "…" } else { "—" }
        },
    );
    if !text.bytes().any(|c| c.is_ascii_digit()) {
        return text.into_owned();
    }
    let text = PERCENT.replace_all(&text, |m: &Captures<'_>| format!("百分之{}", number(&m[1])));
    let text = YEAR.replace_all(&text, |m: &Captures<'_>| format!("{}年", digits(&m[1])));
    NUMBER
        .replace_all(&text, |m: &Captures<'_>| {
            if m[0].len() >= 7 && !m[0].contains('.') {
                digits(&m[0])
            } else {
                number(&m[0])
            }
        })
        .into_owned()
}

fn han(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}')
}

const MARKER: u32 = 0xe000;
fn marker(c: char) -> bool {
    matches!(c, '\u{e000}'..='\u{f8ff}')
}

pub struct Frontend {
    chars: Box<[Option<Syllable>]>,
    phrases: HashMap<Box<str>, Box<[Option<Syllable>]>>,
    max_phrase_bytes: usize,
    latin: HashMap<Box<str>, Box<str>>,
    marked: Vec<Syllable>,
}

impl Frontend {
    pub fn new(root: &Path) -> Result<Self> {
        let dict = root.join("runtime/pypinyin");
        let mut chars = vec![None; 65536].into_boxed_slice();
        {
            let data = fs::read_to_string(dict.join("pinyin_dict.json"))?;
            let readings: HashMap<&str, &str> = serde_json::from_str(&data)?;
            for (key, reading) in readings {
                if let Some(slot) = chars.get_mut(key.parse::<usize>()?) {
                    *slot = Syllable::parse(reading.split(',').next().unwrap());
                }
            }
        }
        let mut max_phrase_bytes = 0;
        let phrases = {
            let data = fs::read_to_string(dict.join("phrases_dict.json"))?;
            let readings: HashMap<&str, Vec<Vec<&str>>> = serde_json::from_str(&data)?;
            let mut cache = HashMap::new();
            let mut phrases = HashMap::with_capacity(readings.len());
            for (word, values) in readings {
                ensure!(
                    word.chars().count() == values.len(),
                    "无效的拼音词条：{word}"
                );
                let mut sounds = Vec::with_capacity(values.len());
                for possible in values {
                    let &first = possible.first().context("拼音词典缺少读音")?;
                    sounds.push(*cache.entry(first).or_insert_with(|| Syllable::parse(first)));
                }
                max_phrase_bytes = max_phrase_bytes.max(word.len());
                phrases.insert(Box::from(word), sounds.into_boxed_slice());
            }
            phrases
        };
        let mut frontend = Self {
            chars,
            phrases,
            max_phrase_bytes,
            latin: HashMap::new(),
            marked: Vec::new(),
        };
        frontend.load_latin(&root.join("zh/mandarin"))?;
        Ok(frontend)
    }

    fn load_latin(&mut self, dir: &Path) -> Result<()> {
        // Plain Hanzi readings participate in context. Fixed readings use one
        // private-use marker per syllable and never merge with adjacent words.
        let mut markers = HashMap::new();
        for file in ["readings.tsv", "names.tsv", "pinyin.tsv"] {
            let data = fs::read_to_string(dir.join(file))?;
            for row in data.trim_start_matches('\u{feff}').lines() {
                if row.is_empty() || row.starts_with('#') {
                    continue;
                }
                let (word, value) = row.split_once('\t').context("中文混读词典格式错误")?;
                let key = word.to_ascii_lowercase().into_boxed_str();
                if file == "readings.tsv" {
                    self.latin.insert(key, value.into());
                    continue;
                }
                let (hanzi, reading) = if file == "names.tsv" {
                    if self.latin.contains_key(&key) {
                        continue;
                    }
                    value.split_once('\t').context("中文人名词典格式错误")?
                } else {
                    ("", value)
                };
                let mut sounds = Vec::new();
                for item in reading.split_whitespace() {
                    sounds.push(Some(
                        Syllable::parse(item).with_context(|| format!("无效拼音：{item}"))?,
                    ));
                }
                if !hanzi.is_empty() {
                    ensure!(
                        hanzi.chars().count() == sounds.len(),
                        "人名读音长度错误：{word}"
                    );
                    sandhi(hanzi, &mut sounds);
                }
                let mut encoded = String::with_capacity(3 * sounds.len());
                for sound in sounds.into_iter().flatten() {
                    let mark = markers.entry(sound).or_insert_with(|| {
                        let code = MARKER + self.marked.len() as u32;
                        self.marked.push(sound);
                        char::from_u32(code).unwrap()
                    });
                    ensure!(marker(*mark), "中文混读词典音节过多");
                    encoded.push(*mark);
                }
                self.latin.insert(key, encoded.into_boxed_str());
            }
        }
        ensure!(
            (b'a'..=b'z').all(|b| self.latin.contains_key(&(b as char).to_string()[..])),
            "英文字母读音缺失"
        );
        Ok(())
    }

    fn prepare(&self, text: &str) -> String {
        static UNIT: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"[a-z0-9]+(?:[._'-][a-z0-9]+)*(?:\+\+|#)?").unwrap());
        static PART: LazyLock<Regex> = LazyLock::new(|| Regex::new("[a-z]+").unwrap());
        let latin = text
            .chars()
            .any(|c| c.is_ascii_alphabetic() || matches!(c, 'Ａ'..='Ｚ' | 'ａ'..='ｚ'));
        if !latin && !text.chars().any(marker) {
            return normalize(text);
        }
        let folded: String = text
            .chars()
            .filter(|&c| !marker(c))
            .map(|c| match c {
                'Ａ'..='Ｚ' | 'ａ'..='ｚ' | '０'..='９' | '．' | '－' | '＋' | '＃' => {
                    char::from_u32(c as u32 - 0xfee0)
                        .unwrap()
                        .to_ascii_lowercase()
                }
                '　' => ' ',
                '‑' | '‐' => '-',
                '’' => '\'',
                _ => c.to_ascii_lowercase(),
            })
            .collect();
        let units: Vec<_> = UNIT.find_iter(&folded).collect();
        let mut out = String::new();
        let (mut pos, mut i) = (0, 0);
        while i < units.len() {
            let unit = units[i];
            out.push_str(&folded[pos..unit.start()]);
            i += 1;
            pos = unit.end();
            let mut best = self.latin.get(unit.as_str());
            let mut key = unit.as_str().to_owned();
            // Longest dictionary phrase wins, but never cross punctuation.
            for j in i..(i + 3).min(units.len()) {
                let gap = &folded[units[j - 1].end()..units[j].start()];
                if gap.is_empty() || !gap.chars().all(char::is_whitespace) {
                    break;
                }
                key.push(' ');
                key.push_str(units[j].as_str());
                if let Some(reading) = self.latin.get(key.as_str()) {
                    best = Some(reading);
                    pos = units[j].end();
                    i = j + 1;
                }
            }
            if let Some(reading) = best {
                out.push_str(reading);
            } else {
                let s = unit.as_str();
                let mut offset = 0;
                for part in PART.find_iter(s) {
                    out.push_str(&s[offset..part.start()]);
                    if let Some(reading) = self.latin.get(part.as_str()) {
                        out.push_str(reading);
                    } else {
                        for k in part.range() {
                            out.push_str(&self.latin[&s[k..k + 1]]);
                        }
                    }
                    offset = part.end();
                }
                out.push_str(&s[offset..]);
            }
        }
        out.push_str(&folded[pos..]);
        normalize(&out)
    }

    fn emit_phrase(&self, text: &str, tokens: &mut Vec<(i64, i64)>) {
        // Every character admitted by han() occupies three UTF-8 bytes.
        let mut sounds = Vec::with_capacity(text.len() / 3);
        let mut rest = text;
        while !rest.is_empty() {
            let longest = rest.len().min(self.max_phrase_bytes) / 3;
            let matched = (2..=longest)
                .rev()
                .find_map(|n| self.phrases.get(&rest[..3 * n]));
            if let Some(phrase) = matched {
                sounds.extend_from_slice(phrase);
                rest = &rest[3 * phrase.len()..];
            } else {
                let c = rest.chars().next().unwrap();
                sounds.push(self.chars[c as usize]);
                rest = &rest[3..];
            }
        }
        sandhi(text, &mut sounds);
        for sound in sounds.into_iter().flatten() {
            sound.emit(tokens);
        }
    }

    pub fn phones(&self, text: &str) -> Result<Vec<(i64, i64)>> {
        let mut text = self.prepare(text);
        text.retain(|c| {
            han(c)
                || marker(c)
                || c.is_whitespace()
                || c.is_ascii_alphabetic()
                || PUNCT.contains(&c)
        });
        let mut tokens = vec![(1, 0)];
        let mut start = 0;
        for (i, c) in text.char_indices() {
            if han(c) {
                continue;
            }
            if i > start {
                self.emit_phrase(&text[start..i], &mut tokens);
            }
            start = i + c.len_utf8();
            if marker(c) {
                self.marked[(c as u32 - MARKER) as usize].emit(&mut tokens);
            } else if let Some(index) = PUNCT.iter().position(|&p| c == p) {
                let token = (5 + index as i64, 0);
                if tokens.last() != Some(&token) {
                    tokens.push(token);
                }
            }
        }
        if start < text.len() {
            self.emit_phrase(&text[start..], &mut tokens);
        }
        ensure!(
            tokens.iter().any(|&(id, _)| id >= FIRST_FINAL as i64),
            "没有可朗读的中文内容"
        );
        tokens.push((2, 0));
        Ok(tokens)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mandarin_readings() -> Result<()> {
        let root = std::env::var_os("MODEL_ROOT").unwrap_or_else(|| "../tiny-voca/models".into());
        let zh = Frontend::new(Path::new(&root))?;
        // nǐ hǎo (third tone sandhi), chóng qìng, yín háng.
        let ids = [1, 23, 104, 27, 65, 5, 32, 94, 29, 146, 134, 27, 84, 8, 2];
        assert_eq!(zh.phones("你好，重庆银行！！")?, ids.map(|id| (id, 0)));
        let ids = [1, 26, 58, 22, 153, 37, 73, 37, 106, 17, 38, 103, 2];
        assert_eq!(zh.phones("Ｋ２-3481")?, ids.map(|id| (id, 0)));
        assert_eq!(zh.phones("New York")?, zh.phones("纽约")?);
        assert_eq!(
            normalize("２０２６ 年 12.50% 1234567"),
            "二零二六年 百分之十二点五零 一二三四五六七"
        );
        assert!(zh.phones("\u{e000}！？").is_err());
        Ok(())
    }
}
