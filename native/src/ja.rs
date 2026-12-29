// Native adaptation of simulacra-inc/chibi-runtime's JS frontend (Apache-2.0).
use std::{fs, path::Path};

use anyhow::{Context, Error, Result, ensure};
use chibi_core::gguf;
use chibi_tts::model::{Model as Voice, Options};
use chibi_yomi::{
    layer1::{Layer1, layer1},
    model::Model as Reader,
    words::Words,
};
use unicode_normalization::UnicodeNormalization;

struct Models<'a> {
    voice: Voice<'a>,
    reader: Reader<'a>,
    words: Words,
    unknown: usize,
}

// Both models borrow tensors directly from their GGUF files. Release the files with the speaker.
self_cell::self_cell! {
    struct Loaded {
        owner: (Vec<u8>, Vec<u8>),
        #[covariant]
        dependent: Models,
    }
}

pub struct Speaker(Loaded);

impl Speaker {
    pub fn new(root: &Path) -> Result<Self> {
        let voice = fs::read(root.join("chibi-runtime/chibi-tts-int8.gguf"))
            .context("无法读取日语语音模型")?;
        let reader = fs::read(root.join("chibi-yomi/chibi-runtime/chibi-yomi-int4.gguf"))
            .context("无法读取日语读音模型")?;
        let dictionary =
            fs::read_to_string(root.join("chibi-yomi/words.tsv")).context("无法读取日语词典")?;
        Loaded::try_new((voice, reader), |(voice, reader)| {
            let voice = gguf::read(voice)
                .and_then(|g| Voice::new(&g))
                .map_err(Error::msg)?;
            let config = &voice.config;
            ensure!(
                config.sample_rate == 24_000.0
                    && config.voices.first().map(String::as_str) == Some("maid-k2-3481"),
                "日语模型音色或采样率不匹配"
            );
            let unknown = config
                .symbols
                .iter()
                .position(|s| s == "<unk>")
                .context("日语音素表缺少 <unk>")?;
            let reader = gguf::read(reader)
                .and_then(|g| Reader::new(&g))
                .map_err(Error::msg)?;
            let words = Words::parse(&dictionary.nfkc().collect::<String>()).map_err(Error::msg)?;
            Ok(Models {
                voice,
                reader,
                words,
                unknown,
            })
        })
        .map(Self)
    }

    pub fn speak(&mut self, text: &str) -> Result<Vec<f32>> {
        let models = self.0.borrow_dependent();
        let mut audio = Vec::new();
        for sentence in sentences(text) {
            models.utterance(&sentence, &mut audio)?;
        }
        ensure!(!audio.is_empty(), "没有可朗读的日语内容。");
        Ok(audio)
    }
}

impl Models<'_> {
    fn utterance(&self, sentence: &str, audio: &mut Vec<f32>) -> Result<()> {
        let normalized: String = sentence.nfkc().collect();
        let (text, spans) = self.words.find(normalized.trim(), &Words::default());
        // Reader::read rejects only sentences beyond its character or mora positions.
        let Ok(reading) = self.reader.read(&text, &spans) else {
            return self.shorter(sentence, audio);
        };
        if reading.tokens.is_empty() {
            return Ok(());
        }
        let mut layer = layer1(&text, &reading.tokens, &reading.long).map_err(Error::msg)?;
        let config = &self.voice.config;
        if layer.symbols.len() + 12 > config.max_tokens {
            return self.shorter(sentence, audio);
        }
        devoice(&mut layer);
        let ids: Vec<_> = layer
            .symbols
            .iter()
            .map(|symbol| {
                config
                    .symbols
                    .iter()
                    .position(|s| s == symbol)
                    .unwrap_or(self.unknown)
            })
            .collect();
        let stress: Vec<_> = layer
            .pitch
            .into_iter()
            .map(|p| {
                if config.pitch_values != 4 && p == 3 {
                    2
                } else {
                    usize::from(p)
                }
            })
            .collect();
        let options = Options {
            voice: 0,
            speed: 1.0,
            pitch_shift: 0.0,
            pitch_range: 1.0,
            seed: 0,
        };
        // Keep the model's predicted durations, including pauses. A long reading may exceed
        // the frame budget even when its phonemes fit the encoder.
        let mut too_long = false;
        let result =
            self.voice
                .synthesize::<String>(&ids, &stress, &options, None, None, |frames| {
                    too_long = frames.iter().sum::<usize>() > config.max_frames;
                    Ok(frames)
                });
        if too_long {
            return self.shorter(sentence, audio);
        }
        let chunk = result.map_err(Error::msg)?.audio;
        if audio.is_empty() {
            *audio = chunk;
        } else {
            audio.extend(chunk);
        }
        Ok(())
    }

    fn shorter(&self, sentence: &str, audio: &mut Vec<f32>) -> Result<()> {
        let mut pieces = sentence
            .split_inclusive(['、', '，', ',', '；', ';', '：', ':'])
            .peekable();
        let first = pieces.next().context("日语句子为空")?;
        if pieces.peek().is_some() {
            self.utterance(first, audio)?;
            for piece in pieces {
                self.utterance(piece, audio)?;
            }
        } else {
            let half = sentence.chars().count().div_ceil(2);
            let (at, _) = sentence
                .char_indices()
                .nth(half)
                .context("日语读音过长，无法继续分段。")?;
            self.utterance(&sentence[..at], audio)?;
            self.utterance(&sentence[at..], audio)?;
        }
        Ok(())
    }
}

// chibi-runtime js/frontend.js, devoice-v2. Yomi emits at most one onset per mora;
// a bare vowel's preceding symbol is never a voiceless consonant.
fn devoice(Layer1 { symbols, pitch }: &mut Layer1) {
    let ends: Vec<_> = symbols
        .iter()
        .enumerate()
        .filter_map(|(i, s)| {
            matches!(s.as_str(), "a" | "i" | "u" | "e" | "o" | "N" | "cl").then_some(i)
        })
        .collect();
    let voiceless = |s: &str| {
        matches!(
            s,
            "k" | "s"
                | "t"
                | "h"
                | "p"
                | "f"
                | "sh"
                | "ch"
                | "ts"
                | "ky"
                | "hy"
                | "py"
                | "fy"
                | "ty"
                | "kw"
        )
    };
    let final_mark = |s: &str| matches!(s, "_" | "?" | "!" | "<eos>");
    let eligible = |k: usize, phones: &[String]| {
        let i = ends[k];
        let onset = &phones[i - 1];
        if !matches!(phones[i].as_str(), "i" | "u") || !voiceless(onset) {
            return false;
        }
        if k + 1 == ends.len() || final_mark(&phones[i + 1]) {
            return onset == "s" && phones[i] == "u";
        }
        let next = ends[k + 1];
        pitch[i] != 3 && phones[next] != "cl" && voiceless(&phones[next - 1])
    };
    let mut k = 0;
    while k < ends.len() {
        if !eligible(k, symbols) {
            k += 1;
            continue;
        }
        // Adjacent morae cannot both devoice. Prefer a following fricative within the phrase.
        if k + 1 < ends.len()
            && !final_mark(&symbols[ends[k] + 1])
            && matches!(
                symbols[ends[k + 1] - 1].as_str(),
                "s" | "sh" | "h" | "f" | "hy" | "fy"
            )
            && eligible(k + 1, symbols)
        {
            k += 1;
        }
        symbols[ends[k]].make_ascii_uppercase();
        k += 2;
    }
}

// Split before NFKC so full-width sentence marks and decimal points remain distinguishable.
fn sentences(text: &str) -> Vec<String> {
    const ENDS: &str = "。．！？!?…";
    const OPEN: &str = "「『（(【〈《“‘";
    const CLOSE: &str = "」』）)】〉》\"'”’";
    let space = |c: char| c.is_whitespace() || c == '\u{feff}';
    let mut body = text.trim_end_matches(space).to_owned();
    let last = body
        .trim_end_matches(|c: char| CLOSE.contains(c))
        .chars()
        .next_back();
    if !last.is_some_and(|c| ENDS.contains(c) || "、，,".contains(c)) {
        body.push('。');
    }
    let mut parts: Vec<String> = Vec::new();
    let mut finish = |part: &mut String| {
        if part.ends_with(' ') {
            part.pop();
        }
        if part.chars().any(char::is_alphanumeric) {
            parts.push(std::mem::take(part));
        } else if let Some(previous) = parts.last_mut() {
            previous.push_str(part);
        }
        part.clear();
    };
    for line in body.split(['\n', '\r']) {
        let mut chars = line.chars().peekable();
        let mut part = String::new();
        let mut depth = 0usize;
        while let Some(c) = chars.next() {
            if space(c) {
                if !part.is_empty() && !part.ends_with(' ') {
                    part.push(' ');
                }
                continue;
            }
            let decimal = c == '．'
                && part.ends_with(char::is_numeric)
                && chars.peek().is_some_and(|c| c.is_numeric());
            part.push(c);
            if OPEN.contains(c) {
                depth += 1;
            } else if CLOSE.contains(c) {
                depth = depth.saturating_sub(1);
            } else if depth == 0 && ENDS.contains(c) && !decimal {
                while let Some(mark) = chars.next_if(|c| CLOSE.contains(*c) || ENDS.contains(*c)) {
                    part.push(mark);
                }
                finish(&mut part);
            }
        }
        finish(&mut part);
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devoicing_respects_accent_pauses_and_fricatives() {
        let mut layer = layer1("どうです?", "キシタ_キ'タ/デス", &[]).unwrap();
        devoice(&mut layer);
        assert_eq!(
            layer.symbols.join(" "),
            "<bos> k i sh I t a _ k i t a <sp> d e s U ? <eos>"
        );
        assert_eq!(layer.pitch[9], 3);
    }

    #[test]
    fn decimals_quotes_and_terminal_marks() {
        assert_eq!(
            sentences("１．５倍！？「はい！」と\t 言う\n次"),
            ["１．５倍！？", "「はい！」と 言う", "次。"]
        );
        assert!(sentences("！？…").is_empty());
    }
}
