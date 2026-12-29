// Rust adaptation of the K2 English frontend and dizione, with eSpeak NG for unknown words.
// See third-party/tiny-voca/NOTICE.
use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde_json::Value;
use std::{
    collections::HashMap,
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

type Table = HashMap<String, Vec<String>>;
type Form<'a> = Vec<(&'a str, i64)>;

pub struct Frontend {
    ids: HashMap<String, i64>,
    lexicon: String,
    offsets: Vec<u32>,
    functions: Table,
    phrases: Table,
    exceptions: Table,
    letters: Table,
    abbreviations: Table,
    chat: Table,
    measures: Table,
    homographs: Value,
    rules: Vec<Vec<String>>,
    tokens: Regex,
}

struct Word {
    text: String,
    spell: bool,
    capital: bool,
    attach: bool,
}

impl Word {
    fn new(raw: &str) -> Self {
        Self {
            text: raw.trim_start_matches('*').to_lowercase(),
            spell: raw.starts_with('*'),
            capital: raw.starts_with(|c: char| c.is_ascii_uppercase()),
            attach: false,
        }
    }
}

struct Unit<'a> {
    word: &'a str,
    phones: Form<'a>,
    class: &'a str,
    strong: Option<&'a str>,
    attach: bool,
}

impl Frontend {
    pub fn new(root: &Path) -> Result<Self> {
        let en = root.join("en/phonemizer");
        let data = root.join("runtime/dizione/data");
        let config: Value = serde_json::from_slice(&fs::read(root.join("en/onnx/config.json"))?)?;
        let mut ids = HashMap::new();
        for (id, symbol) in config["symbols"]
            .as_array()
            .context("英语音素表缺失")?
            .iter()
            .enumerate()
        {
            ids.insert(
                symbol.as_str().context("英语音素表格式错误")?.to_owned(),
                id as i64,
            );
        }
        // The official TSV is sorted. Keep only one byte offset per entry, not 125k strings.
        let lexicon = fs::read_to_string(en.join("lexicon.tsv"))?;
        let mut offsets = Vec::with_capacity(125000);
        let mut offset = 0;
        let mut previous = "";
        for line in lexicon.split_inclusive('\n') {
            let (word, _) = line.split_once('\t').context("英语词典格式错误")?;
            ensure!(word > previous, "英语词典未排序");
            previous = word;
            offsets.push(offset);
            offset += line.len() as u32;
        }
        let columns = Regex::new(r"\t+| {2,}")?;
        let rows = |name: &str, min: usize| -> Result<Vec<Vec<String>>> {
            let text =
                fs::read_to_string(data.join(name)).with_context(|| format!("读取 {name} 失败"))?;
            text.lines()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.starts_with('#'))
                .map(|line| {
                    let fields: Vec<_> = columns.split(line).map(|s| s.trim().to_owned()).collect();
                    ensure!(fields.len() >= min, "{name} 格式错误");
                    Ok(fields)
                })
                .collect()
        };
        let table = |name, min| -> Result<Table> {
            Ok(rows(name, min)?
                .into_iter()
                .map(|mut row| (row.remove(0), row))
                .collect())
        };
        Ok(Self {
            ids,
            lexicon,
            offsets,
            functions: table("function_words.txt", 3)?,
            phrases: table("phrases.txt", 3)?,
            letters: table("letters.txt", 2)?,
            exceptions: table("exceptions.txt", 2)?,
            abbreviations: table("abbreviations.txt", 3)?,
            chat: table("chat.txt", 2)?,
            measures: table("units.txt", 3)?,
            homographs: serde_json::from_slice(&fs::read(en.join("homographs.json"))?)?,
            rules: rows("homograph_rules.txt", 3)?,
            tokens: Regex::new(concat!(
                r"(?:[a-zA-Z]\.)+[a-zA-Z]\.?|[0-9]{1,2}:[0-5][0-9]|",
                r"[$£€¥₹]?(?:(?:[0-9]{1,3}(?:,[0-9]{3})+|[0-9]+)(?:\.[0-9]+)?|\.[0-9]+)(?i:st\b|nd\b|rd\b|th\b)?|",
                r"(?i:\b(?:w/o|n/a|gr8|g2g|b4|l8r|2day|2moro|2nite|km/h|m/s)\b|°[cf]?|μ[gm])|",
                r"'?[a-zA-Z]+(?:'[a-zA-Z]+)*|\.{3,}|--+|\S"
            ))?,
        })
    }

    fn lookup(&self, word: &str) -> Option<&str> {
        if let Some(row) = self.exceptions.get(word) {
            return Some(&row[0]);
        }
        let index = self
            .offsets
            .binary_search_by(|&offset| {
                self.lexicon[offset as usize..]
                    .split_once('\t')
                    .unwrap()
                    .0
                    .cmp(word)
            })
            .ok()?;
        let line = self.lexicon[self.offsets[index] as usize..]
            .lines()
            .next()?;
        Some(line.split_once('\t')?.1)
    }

    fn punctuation(&self, word: &str) -> bool {
        self.ids.get(word).is_some_and(|id| (5..17).contains(id))
    }

    fn abbreviation(&self, raw: &str, key: &str, dot: bool, next: &str) -> Option<&str> {
        let upper = |c: char| c.is_ascii_uppercase();
        let digit = next.starts_with(|c: char| c.is_ascii_digit());
        if (dot || next.starts_with(upper)) && (key == "dr" || key == "st") {
            return Some(
                match (
                    key,
                    next.is_empty() || next.starts_with(|c: char| c.is_ascii_punctuation()),
                ) {
                    ("dr", false) => "doctor",
                    ("dr", true) => "drive",
                    (_, false) => "saint",
                    (_, true) => "street",
                },
            );
        }
        let row = self.abbreviations.get(key)?;
        match row[0].as_str() {
            "title" if dot || (raw.starts_with(upper) && next.starts_with(upper)) => Some(&row[1]),
            "number" if dot && digit => Some(&row[1]),
            "small" if dot && !raw.bytes().all(|c| c.is_ascii_uppercase()) => Some(&row[1]),
            "always" if dot && key == "est" && !digit => Some("estimated"),
            "always" if dot => Some(&row[1]),
            _ => None,
        }
    }

    fn words(&self, text: &str) -> Vec<Word> {
        let text: String = text
            .nfkd()
            .filter(|&c| !is_combining_mark(c))
            .map(|c| match c {
                '‘' | '’' | '‚' | '‛' | '`' => '\'',
                '“' | '”' | '„' | '‟' | '«' | '»' => '"',
                '–' | '―' => '—',
                '[' | '{' => '(',
                ']' | '}' => ')',
                '。' => '.',
                '、' => ',',
                '⁄' => '/',
                '−' => '-',
                _ => c,
            })
            .collect();
        let mut out: Vec<Word> = Vec::new();
        let mut tokens = self.tokens.find_iter(&text).peekable();
        let mut attach = false;
        while let Some(token) = tokens.next() {
            let mut raw = token.as_str();
            let tail = &text[token.end()..];
            let before = out.len();
            let first = raw.chars().next().unwrap();
            if let Some(row) = self
                .chat
                .get(raw)
                .filter(|_| raw.as_bytes().iter().any(u8::is_ascii_digit))
            {
                out.extend(row[0].split_whitespace().map(Word::new));
            } else if first.is_ascii_digit()
                || (matches!(first, '.' | '$' | '£' | '€' | '¥' | '₹')
                    && raw.len() > first.len_utf8()
                    && raw.chars().any(|c| c.is_ascii_digit()))
            {
                let next = tokens.peek().map(|t| t.as_str()).unwrap_or("");
                let key = next.to_lowercase();
                let measure = self
                    .measures
                    .get(next)
                    .or_else(|| self.measures.get(&key).filter(|row| row.len() == 2));
                let am_pm = matches!(key.as_str(), "am" | "pm" | "a.m." | "p.m.");
                number(&mut out, raw, am_pm, measure.is_some());
                if let Some(row) = measure {
                    out.extend(
                        row[usize::from(raw != "1")]
                            .split_whitespace()
                            .map(Word::new),
                    );
                    tokens.next();
                } else if am_pm && !next.contains('.') {
                    let mut name = Word::new(next);
                    name.spell = true;
                    out.push(name);
                    tokens.next();
                }
            } else if first.is_ascii_alphabetic() && raw.contains('.') {
                let letters = raw.replace('.', "");
                match letters.to_ascii_lowercase().as_str() {
                    "eg" => out.extend([Word::new("for"), Word::new("example")]),
                    "ie" => out.extend([Word::new("that"), Word::new("is")]),
                    _ => {
                        let mut name = Word::new(&letters);
                        name.spell = true;
                        out.push(name);
                    }
                }
                if raw.ends_with('.') && tail.trim().is_empty() {
                    out.push(Word::new("."));
                }
            } else if first.is_ascii_alphabetic() || (first == '\'' && raw.len() > 1) {
                if raw.starts_with('\'') && self.lookup(&raw.to_ascii_lowercase()).is_none() {
                    out.push(Word::new("'"));
                    raw = &raw[1..];
                }
                let mut word = Word::new(raw);
                let key = word.text.as_str();
                let dot = tail.starts_with('.') && !tail.starts_with("..");
                let next = tail.strip_prefix('.').unwrap_or(tail).trim_start();
                let chat = self.chat.get(key).filter(|row| {
                    (raw.len() > 1 || !word.capital)
                        && (row.len() == 1 || (out.is_empty() && next.is_empty()))
                });
                if let Some(expanded) = self.abbreviation(raw, key, dot, next) {
                    out.extend(expanded.split_whitespace().map(Word::new));
                    if dot && !next.is_empty() {
                        tokens.next();
                    }
                } else if let Some(row) = chat {
                    if row[0] != "-" {
                        out.extend(row[0].split_whitespace().map(Word::new));
                    }
                } else {
                    let stem = raw.strip_suffix("'s").unwrap_or(raw);
                    let upper = stem.bytes().all(|c| c.is_ascii_uppercase());
                    let initial = matches!(
                        stem,
                        "US" | "IT"
                            | "AI"
                            | "ID"
                            | "UN"
                            | "EU"
                            | "UK"
                            | "LA"
                            | "AD"
                            | "BC"
                            | "AM"
                            | "PM"
                            | "OS"
                            | "PE"
                            | "PA"
                            | "MA"
                            | "LED"
                            | "SAT"
                            | "RIP"
                            | "ER"
                            | "API"
                            | "CPU"
                            | "GPU"
                            | "TTS"
                            | "USA"
                            | "USB"
                    );
                    word.spell = if stem.len() == 1 {
                        !matches!(key, "a" | "i")
                            || (raw == "A"
                                && out.last().is_some_and(|w| {
                                    matches!(
                                        w.text.as_str(),
                                        "plan" | "grade" | "vitamin" | "type" | "option" | "class"
                                    )
                                }))
                    } else {
                        upper && stem.len() <= 5 && (initial || self.lookup(key).is_none())
                    };
                    out.push(word);
                }
            } else {
                let digit = tail.starts_with(|c: char| c.is_ascii_digit());
                let prev = text[..token.start()].chars().next_back().unwrap_or(' ');
                let spoken = match raw {
                    "&" => "and",
                    "@" => "at",
                    "%" => "percent",
                    "+" => "plus",
                    "=" => "equals",
                    "×" => "times",
                    "÷" => "divided by",
                    "#" if digit => "number",
                    "#" => "hashtag",
                    "-" | "—" if digit && prev.is_ascii_digit() => "to",
                    "-" if digit && !prev.is_alphanumeric() => "minus",
                    "-" if prev.is_whitespace() && tail.starts_with(char::is_whitespace) => "—",
                    "-" => {
                        attach = prev.is_ascii_alphabetic()
                            && tail.starts_with(|c: char| c.is_ascii_alphabetic());
                        continue;
                    }
                    _ if raw.starts_with("--") => "—",
                    _ if raw.starts_with("...") => "…",
                    _ if self.punctuation(raw) => raw,
                    _ => "",
                };
                out.extend(spoken.split_whitespace().map(Word::new));
            }
            if let Some(word) = out.get_mut(before) {
                word.attach = attach;
            }
            attach = false;
        }
        out
    }

    fn spell(&self, text: &str) -> Form<'_> {
        let letters = text.strip_suffix("'s").unwrap_or(text);
        let mut form = Vec::new();
        for i in 0..letters.len() {
            if let Some(row) = self.letters.get(&letters[i..=i]) {
                form.extend(
                    parse(&row[0])
                        .map(|(p, s)| (p, if s > 0 && i + 1 < letters.len() { 2 } else { s })),
                );
            }
        }
        if text != letters {
            plural(&mut form);
        }
        form
    }

    fn units<'a>(&'a self, words: &'a [Word]) -> Vec<Unit<'a>> {
        let mut units = Vec::with_capacity(words.len());
        let mut i = 0;
        while i < words.len() {
            let w = &words[i];
            let key = w.text.as_str();
            let mut unit = Unit {
                word: key,
                phones: Vec::new(),
                class: "c",
                strong: None,
                attach: w.attach,
            };
            if w.spell {
                unit.phones = self.spell(key);
            } else if self.punctuation(key) {
                unit.class = "mark";
            } else {
                let pair = words
                    .get(i + 1)
                    .filter(|n| !n.attach && !n.spell)
                    .and_then(|n| self.phrases.get_key_value(&format!("{} {}", key, n.text)));
                let function = if let Some((name, row)) = pair {
                    i += 1;
                    if let Some((first, second)) = row[1].split_once('|') {
                        unit.phones = parse(first).collect();
                        units.push(unit);
                        units.push(Unit {
                            word: &words[i].text,
                            phones: parse(second).collect(),
                            class: "p",
                            strong: None,
                            attach: false,
                        });
                        i += 1;
                        continue;
                    }
                    unit.word = name;
                    Some(row)
                } else {
                    self.functions.get(key)
                };
                if let Some(row) = function {
                    unit.class = &row[0];
                    unit.phones = parse(&row[1]).collect();
                    unit.strong = row.get(2).map(String::as_str);
                } else if let Some(form) = self.homograph(words, i) {
                    unit.phones = parse(form).collect();
                } else if let Some(form) = self.lookup(key) {
                    unit.phones = parse(form).collect();
                } else if let Some(stem) = key.strip_suffix("'s").and_then(|s| self.lookup(s)) {
                    unit.phones = parse(stem).collect();
                    plural(&mut unit.phones);
                }
            }
            units.push(unit);
            i += 1;
        }
        units
    }

    // No --stdin: eSpeak NG then handles each newline as a separate utterance.
    // Batch only unknown spellings and keep their original places in the clause.
    fn unknowns<'a>(&'a self, units: &mut [Unit<'a>]) -> Result<()> {
        let mut input = String::new();
        for unit in units
            .iter()
            .filter(|u| u.class != "mark" && u.phones.is_empty())
        {
            input.push_str(unit.word);
            input.push('\n');
        }
        if input.is_empty() {
            return Ok(());
        }
        let mut child = Command::new("espeak-ng")
            .args(["-q", "--ipa", "--sep=_", "-v", "en-us"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("无法启动英语拼读器 espeak-ng")?;
        let sent = child.stdin.take().unwrap().write_all(input.as_bytes());
        let output = child.wait_with_output()?;
        sent?;
        ensure!(output.status.success(), "英语拼读失败");
        let mut lines = std::str::from_utf8(&output.stdout)?
            .lines()
            .filter(|s| !s.trim().is_empty());
        for unit in units
            .iter_mut()
            .filter(|u| u.class != "mark" && u.phones.is_empty())
        {
            let line = lines.next().context("英语拼读器返回的单词数不匹配")?;
            for part in line.split_whitespace() {
                let mut tag = false;
                for phone in part.split('_') {
                    if phone.contains('(') {
                        tag = true;
                    }
                    if tag {
                        tag = !phone.contains(')');
                        continue;
                    }
                    let stress = if phone.contains('ˈ') {
                        1
                    } else if phone.contains('ˌ') {
                        2
                    } else {
                        0
                    };
                    let clean = phone.trim_start_matches(['ˈ', 'ˌ']);
                    if clean.is_empty() {
                        continue;
                    }
                    let canonical = match clean {
                        "r" | "ɻ" | "ʁ" => "ɹ",
                        "x" => "k",
                        "ç" => "h",
                        "ɬ" | "ɫ" => "l",
                        "ɲ" => "n j",
                        "ts" => "t s",
                        "dz" => "d z",
                        "β" => "v",
                        "ɣ" | "g" => "ɡ",
                        "ʎ" => "l j",
                        "a" | "ɛ̃" => "æ",
                        "aː" | "ɑ" | "ɒ" | "ɑ̃" => "ɑː",
                        "ɔ̃" => "ɔː",
                        "e" | "eː" => "eɪ",
                        "o" | "əʊ" => "oʊ",
                        "u" | "y" | "yː" => "uː",
                        "ø" | "øː" | "œ" | "ɜ" => "ɜː",
                        "ɛː" => "ɛ",
                        "ɪː" => "ɪ",
                        "eə" => "ɛɹ",
                        "ɪə" => "iə",
                        "ʊə" => "ʊɹ",
                        "aʊɚ" => "aʊ ɚ",
                        "l̩" => "əl",
                        "m̩" => "ə m",
                        _ => clean,
                    };
                    for (i, p) in canonical.split_whitespace().enumerate() {
                        let symbol = self
                            .ids
                            .get_key_value(p)
                            .map_or("<unk>", |(k, _)| k.as_str());
                        unit.phones.push((symbol, if i == 0 { stress } else { 0 }));
                    }
                }
            }
            ensure!(!unit.phones.is_empty(), "英语拼读器未返回音素");
        }
        ensure!(lines.next().is_none(), "英语拼读器返回的单词数不匹配");
        Ok(())
    }

    pub fn phones(&self, text: &str) -> Result<Vec<(i64, i64)>> {
        let words = self.words(text);
        let mut units = self.units(&words);
        self.unknowns(&mut units)?;
        let mut out = vec![(self.ids["<bos>"], 0)];
        let mut spoken = false;
        let mut start = 0;
        for end in 0..=units.len() {
            if end < units.len() && units[end].class != "mark" {
                continue;
            }
            let clause = &mut units[start..end];
            stress_clause(clause, |p| {
                self.ids.get(p).is_some_and(|id| *id >= self.ids["ə"])
            });
            for (i, unit) in clause.iter().enumerate() {
                if i > 0 && !unit.attach {
                    out.push((self.ids["<sp>"], 0));
                }
                for &(p, stress) in &unit.phones {
                    out.push((
                        *self
                            .ids
                            .get(p)
                            .with_context(|| format!("未知英语音素：{p}"))?,
                        stress,
                    ));
                    spoken = true;
                }
            }
            if let Some(mark) = units.get(end) {
                let token = (self.ids[mark.word], 0);
                if out.last() != Some(&token) {
                    out.push(token);
                }
            }
            start = end + 1;
        }
        ensure!(spoken, "没有可朗读的英语单词或数字");
        out.push((self.ids["<eos>"], 0));
        Ok(out)
    }
}

const SMALL: [&str; 20] = [
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
];

fn cardinal(out: &mut Vec<Word>, mut n: u64) {
    const TENS: [&str; 8] = [
        "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
    ];
    for (scale, word) in [
        (1_000_000_000_000_000_000, "quintillion"),
        (1_000_000_000_000_000, "quadrillion"),
        (1_000_000_000_000, "trillion"),
        (1_000_000_000, "billion"),
        (1_000_000, "million"),
        (1000, "thousand"),
        (100, "hundred"),
    ] {
        if n >= scale {
            cardinal(out, n / scale);
            out.push(Word::new(word));
            n %= scale;
            if n == 0 {
                return;
            }
        }
    }
    if n >= 20 {
        out.push(Word::new(TENS[n as usize / 10 - 2]));
        n %= 10;
        if n == 0 {
            return;
        }
    }
    out.push(Word::new(SMALL[n as usize]));
}

fn digits(out: &mut Vec<Word>, text: &str) {
    out.extend(
        text.bytes()
            .filter(u8::is_ascii_digit)
            .map(|b| Word::new(SMALL[(b - b'0') as usize])),
    );
}

fn number(out: &mut Vec<Word>, raw: &str, am_pm: bool, measured: bool) {
    if let Some((hour, minute)) = raw.split_once(':') {
        let hour = hour.parse::<u64>().unwrap();
        let minute = minute.parse::<u64>().unwrap();
        if hour == 0 && minute == 0 && !am_pm {
            out.push(Word::new("midnight"));
        } else {
            cardinal(out, hour);
            if minute > 0 {
                if minute < 10 {
                    out.push(Word::new("oh"));
                }
                cardinal(out, minute);
            } else if !am_pm {
                out.push(Word::new(if hour > 12 { "hundred" } else { "o'clock" }));
            }
        }
        return;
    }
    let currency = match raw.chars().next() {
        Some('$') => Some(("dollar", "dollars", "cent", "cents")),
        Some('£') => Some(("pound", "pounds", "penny", "pence")),
        Some('€') => Some(("euro", "euros", "cent", "cents")),
        Some('¥') => Some(("yen", "yen", "", "")),
        Some('₹') => Some(("rupee", "rupees", "paisa", "paise")),
        _ => None,
    };
    let clean = raw
        .trim_start_matches(['$', '£', '€', '¥', '₹'])
        .trim_end_matches(|c: char| c.is_ascii_alphabetic())
        .replace(',', "");
    let (whole, fraction) = clean.split_once('.').unwrap_or((&clean, ""));
    let ordinal = raw.ends_with(|c: char| c.is_ascii_alphabetic());
    let Ok(n) = (if whole.is_empty() {
        Ok(0)
    } else {
        whole.parse::<u64>()
    }) else {
        digits(out, whole);
        if !fraction.is_empty() {
            out.push(Word::new("point"));
            digits(out, fraction);
        }
        return;
    };
    if let Some((one, many, cent, cents)) = currency {
        if fraction.len() <= 2 && !cent.is_empty() {
            let change =
                fraction.parse::<u64>().unwrap_or(0) * if fraction.len() == 1 { 10 } else { 1 };
            if n != 0 || change == 0 {
                cardinal(out, n);
                out.push(Word::new(if n == 1 { one } else { many }));
            }
            if change != 0 {
                if n != 0 {
                    out.push(Word::new("and"));
                }
                cardinal(out, change);
                out.push(Word::new(if change == 1 { cent } else { cents }));
            }
            return;
        }
    }
    let year =
        !ordinal && !measured && currency.is_none() && raw.len() == 4 && (1100..=2099).contains(&n);
    if year && !(2000..2010).contains(&n) {
        cardinal(out, n / 100);
        if n % 100 == 0 {
            out.push(Word::new("hundred"));
        } else {
            if n % 100 < 10 {
                out.push(Word::new("oh"));
            }
            cardinal(out, n % 100);
        }
    } else if fraction.is_empty()
        && (whole.len() > 1 && whole.starts_with('0')
            || whole.len() > 18
            || (raw.len() >= 7 && raw == whole && !whole.ends_with("000")))
    {
        digits(out, whole);
    } else if !whole.is_empty() || currency.is_some() {
        cardinal(out, n);
    }
    if !fraction.is_empty() {
        out.push(Word::new("point"));
        digits(out, fraction);
    }
    if let Some((one, many, _, _)) = currency {
        out.push(Word::new(if n == 1 && fraction.is_empty() {
            one
        } else {
            many
        }));
    }
    if ordinal {
        let word = &mut out.last_mut().unwrap().text;
        *word = match word.as_str() {
            "one" => "first".into(),
            "two" => "second".into(),
            "three" => "third".into(),
            "five" => "fifth".into(),
            "eight" => "eighth".into(),
            "nine" => "ninth".into(),
            "twelve" => "twelfth".into(),
            s if s.ends_with('y') => format!("{}ieth", &s[..s.len() - 1]),
            s => format!("{s}th"),
        };
    }
}

fn tag(w: &Word) -> &'static str {
    match w.text.as_str() {
        "to" => "TO",
        "the" | "a" | "an" | "this" | "that" | "these" | "those" | "every" | "each" | "no"
        | "some" | "any" | "another" | "such" | "what" | "which" | "whose" => "DET",
        "my" | "your" | "his" | "her" | "its" | "our" | "their" => "POSS",
        "i" | "you" | "he" | "she" | "it" | "we" | "they" | "who" => "SUBJ",
        "me" | "him" | "us" | "them" => "OBJ",
        "will" | "would" | "shall" | "should" | "can" | "could" | "may" | "might" | "must"
        | "won't" | "can't" | "cannot" | "couldn't" | "shouldn't" | "wouldn't" | "let's"
        | "please" => "MODAL",
        "do" | "does" | "did" | "don't" | "doesn't" | "didn't" => "DO",
        "am" | "is" | "are" | "was" | "were" | "be" | "been" | "being" | "isn't" | "aren't"
        | "wasn't" | "weren't" | "i'm" | "you're" | "we're" | "they're" | "he's" | "she's"
        | "it's" | "that's" | "there's" => "BE",
        "have" | "has" | "had" | "having" | "haven't" | "hasn't" | "hadn't" | "i've" | "you've"
        | "we've" | "they've" => "HAVE",
        "not" | "never" => "NEG",
        "of" | "in" | "on" | "at" | "by" | "for" | "from" | "with" | "into" | "onto" | "over"
        | "under" | "about" | "after" | "before" | "between" | "through" | "during" | "without"
        | "within" | "against" | "among" | "around" | "across" | "behind" | "beside" | "near"
        | "upon" | "toward" | "towards" | "as" | "than" | "like" => "PREP",
        "and" | "or" | "but" | "nor" | "so" | "yet" | "if" | "because" | "although" | "though"
        | "while" | "when" | "where" | "unless" | "until" | "since" | "whether" => "CONJ",
        "very" | "too" | "quite" | "rather" | "more" | "most" | "less" | "least" | "also"
        | "just" | "only" | "even" | "still" | "always" | "often" | "sometimes" | "usually"
        | "again" | "now" | "then" | "here" | "there" | "soon" | "already" | "almost" => "ADV",
        s if !s.starts_with(|c: char| c.is_ascii_alphabetic()) => "PUNCT",
        s if s.ends_with("'s") && s.len() > 3 => "POS",
        s if s.ends_with("ly") && s.len() > 3 => "LY",
        s if s.ends_with("ing") && s.len() > 4 => "ING",
        s if s.ends_with("ed") && s.len() > 3 => "ED",
        s if s.ends_with('s') && !s.ends_with("ss") && s.len() > 3 => "S",
        _ if w.capital => "CAP",
        _ => "W",
    }
}

impl Frontend {
    fn homograph(&self, words: &[Word], i: usize) -> Option<&str> {
        let key = &words[i].text;
        let entry = self.homographs["words"].get(key)?;
        if self.exceptions.contains_key(key) {
            return None;
        }
        let senses = entry["senses"].as_array()?;
        let at = |delta: isize| {
            let boundary = if delta < 0 { "<s>" } else { "</s>" };
            words
                .get(i.wrapping_add_signed(delta))
                .map_or((boundary, boundary), |w| (w.text.as_str(), tag(w)))
        };
        let (p1, tp1) = at(-1);
        let (p2, tp2) = at(-2);
        let (n1, tn1) = at(1);
        let (n2, tn2) = at(2);
        let nearby = &words[i.saturating_sub(6)..words.len().min(i + 7)];
        for row in self.rules.iter().filter(|row| row[0] == *key) {
            let matched = row[2].split(';').all(|condition| {
                let (test, choices) = condition.trim().split_once(':').unwrap_or(("first", ""));
                let has = |s: &str| choices.split_whitespace().any(|v| v == s);
                match test {
                    "first" => i == 0,
                    "joined" => words[i].attach && has(p1),
                    "next" => has(n1),
                    "near" => nearby.iter().any(|w| has(&w.text)),
                    _ => words[..i]
                        .iter()
                        .rev()
                        .take(5)
                        .find(|w| {
                            let t = tag(w);
                            !matches!(t, "ADV" | "NEG" | "LY")
                                && !(test == "aux" && matches!(t, "SUBJ" | "OBJ" | "DET" | "POSS"))
                        })
                        .is_some_and(|w| match w.text.as_str() {
                            s if s.ends_with("'ll") => has("will"),
                            s if s.ends_with("'ve") => has("have"),
                            s => has(s),
                        }),
                }
            });
            if matched {
                return senses.iter().find(|s| s["id"] == row[1])?["phones"].as_str();
            }
        }
        // Dizione's linear classifier: shared grammatical features, then per-word features.
        let mut features = vec![
            format!("tp1={tp1}"),
            format!("tp2={tp2}"),
            format!("tn1={tn1}"),
            format!("tn2={tn2}"),
            format!("tp2p1={tp2}+{tp1}"),
            format!("tp1n1={tp1}+{tn1}"),
            format!("tn1n2={tn1}+{tn2}"),
        ];
        if i == 0 {
            features.push("first".into());
        } else if words[i].capital {
            features.push("cap".into());
        }
        let shared = features.len();
        features.extend([
            format!("p1={p1}"),
            format!("p2={p2}"),
            format!("n1={n1}"),
            format!("n2={n2}"),
        ]);
        for (j, w) in nearby.iter().enumerate() {
            if w.text != *key && tag(w) != "PUNCT" && !nearby[..j].iter().any(|x| x.text == w.text)
            {
                features.push(format!("w={}", w.text));
            }
        }
        let score = |bias: &Value, weights: &Value, limit: usize| {
            bias.as_f64().unwrap_or_default()
                + features[..limit]
                    .iter()
                    .filter_map(|f| weights.get(f)?.as_f64())
                    .sum::<f64>()
        };
        let model = &entry["model"];
        let sense = if model["kind"] == "noun-verb" {
            let pooled = &self.homographs["pooled"];
            let verb = score(&pooled["bias"], &pooled["weights"], shared)
                + score(&model["bias"], &model["weights"], features.len());
            senses.iter().find(|s| (s["role"] == "v") == (verb > 0.0))?
        } else {
            let mut best = f64::NEG_INFINITY;
            let mut selected = senses.first()?;
            for (j, sense) in senses.iter().enumerate() {
                let s = score(&model["bias"][j], &model["weights"][j], features.len());
                if s > best {
                    best = s;
                    selected = sense;
                }
            }
            selected
        };
        sense["phones"].as_str()
    }
}

fn plural(form: &mut Form<'_>) {
    match form.last().map(|p| p.0) {
        Some("s" | "z" | "ʃ" | "ʒ" | "tʃ" | "dʒ") => form.extend([("ᵻ", 0), ("z", 0)]),
        Some("p" | "t" | "k" | "f" | "θ" | "h" | "ʔ") => form.push(("s", 0)),
        _ => form.push(("z", 0)),
    }
}

// Dizione tables use inventory IPA or CMUdict notation for exceptions.
fn parse(text: &str) -> impl Iterator<Item = (&str, i64)> {
    text.split_whitespace().map(|part| {
        if let Some(p) = part.strip_prefix('ˈ') {
            return (p, 1);
        }
        if let Some(p) = part.strip_prefix('ˌ') {
            return (p, 2);
        }
        if !part.as_bytes()[0].is_ascii_uppercase() {
            return (part, 0);
        }
        let stress = part
            .chars()
            .last()
            .and_then(|c| c.to_digit(10))
            .unwrap_or(0) as i64;
        let p = match part.trim_end_matches(['0', '1', '2']) {
            "B" => "b",
            "CH" => "tʃ",
            "D" => "d",
            "DH" => "ð",
            "F" => "f",
            "G" => "ɡ",
            "HH" => "h",
            "JH" => "dʒ",
            "K" => "k",
            "L" => "l",
            "M" => "m",
            "N" => "n",
            "NG" => "ŋ",
            "P" => "p",
            "R" => "ɹ",
            "S" => "s",
            "SH" => "ʃ",
            "T" => "t",
            "TH" => "θ",
            "V" => "v",
            "W" => "w",
            "Y" => "j",
            "Z" => "z",
            "ZH" => "ʒ",
            "AH" if stress == 0 => "ə",
            "ER" if stress == 0 => "ɚ",
            "IY" if stress == 0 => "i",
            "AA" => "ɑː",
            "AE" => "æ",
            "AH" => "ʌ",
            "AO" => "ɔː",
            "AW" => "aʊ",
            "AY" => "aɪ",
            "EH" => "ɛ",
            "ER" => "ɜː",
            "EY" => "eɪ",
            "IH" => "ɪ",
            "IY" => "iː",
            "OW" => "oʊ",
            "OY" => "ɔɪ",
            "UH" => "ʊ",
            "UW" => "uː",
            _ => part,
        };
        (p, stress)
    })
}

fn stress_clause(units: &mut [Unit<'_>], vowel: impl Fn(&str) -> bool) {
    let promote = |form: &mut Form<'_>| {
        if form.iter().any(|p| p.1 == 1) {
            return;
        }
        let target = form
            .iter()
            .rposition(|p| p.1 == 2)
            .or_else(|| form.iter().position(|p| vowel(p.0)));
        if let Some(i) = target {
            form[i].1 = 1;
        }
    };
    let mut primary = false;
    let mut stressed = false;
    let count = units.len();
    for (i, u) in units.iter_mut().enumerate().rev() {
        let stronger = match u.class {
            "uf" | "pf" => i + 1 == count,
            "ur" | "s" | "si" => !primary,
            _ => false,
        };
        if stronger {
            if let Some(form) = u.strong {
                u.phones = parse(form).collect();
            } else {
                promote(&mut u.phones);
            }
        } else if matches!(u.class, "u" | "uf" | "ur") || (u.class == "si" && i > 0) {
            for p in &mut u.phones {
                p.1 = 0;
            }
        }
        primary |= u.phones.iter().any(|p| p.1 == 1);
        stressed |= primary || u.phones.iter().any(|p| p.1 != 0);
    }
    if !stressed {
        if let Some(u) = units
            .iter_mut()
            .rev()
            .find(|u| u.phones.iter().any(|p| vowel(p.0)))
        {
            promote(&mut u.phones);
        }
    }
    for i in 1..count {
        if !vowel(units[i].phones[0].0) {
            continue;
        }
        let next = units[i].word.split_whitespace().next().unwrap();
        let u = &mut units[i - 1];
        let last = u.phones.last_mut().unwrap();
        match (u.word.split_whitespace().next_back().unwrap(), last.0) {
            ("the", "ə") => last.0 = "ɪ",
            ("to", "ə") => last.0 = "ʊ",
            _ if matches!(next, "and" | "or" | "if") => (),
            ("it" | "at", "t") => last.0 = "ɾ",
            (_, "ɑːɹ" | "ɔːɹ" | "oːɹ" | "ɪɹ" | "ɛɹ" | "ʊɹ") => {
                last.0 = last.0.trim_end_matches('ɹ');
                u.phones.push(("ɹ", 0));
            }
            (_, "ɚ" | "ɜː" | "aɪɚ") => u.phones.push(("ɹ", 0)),
            _ => (),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_pronunciation() -> Result<()> {
        let models = Path::new("/models");
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tiny-voca/models");
        let en = Frontend::new(if models.join("en").is_dir() {
            models
        } else {
            &source
        })?;
        assert_eq!(
            en.phones("Hello, world!!")?,
            [
                (1, 0),
                (31, 0),
                (43, 0),
                (35, 0),
                (62, 1),
                (5, 0),
                (38, 0),
                (58, 1),
                (35, 0),
                (20, 0),
                (8, 0),
                (2, 0),
            ]
        );
        assert_eq!(
            en.phones("The apple.")?,
            [
                (1, 0),
                (26, 0),
                (47, 0),
                (3, 0),
                (51, 1),
                (17, 0),
                (74, 0),
                (6, 0),
                (2, 0),
            ]
        );
        assert_eq!(
            en.phones("A.I.")?,
            [(1, 0), (59, 2), (60, 1), (6, 0), (2, 0)]
        );
        assert_eq!(
            en.phones("Dr. Smith paid $12.50.")?,
            en.phones("Doctor Smith paid twelve dollars and fifty cents.")?
        );
        assert!(
            en.phones("I have read it.")?
                .windows(3)
                .any(|w| w == [(36, 0), (50, 1), (20, 0)])
        );
        assert!(
            en.phones("I can read it.")?
                .windows(3)
                .any(|w| w == [(36, 0), (49, 1), (20, 0)])
        );
        assert!(en.phones("...?!").is_err());
        Ok(())
    }
}
