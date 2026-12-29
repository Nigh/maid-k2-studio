use crate::{en, ja, zh};
use anyhow::{Result, bail, ensure};
use ort::{ep, session::Session, value::Tensor};
use rand::{SeedableRng, rngs::SmallRng};
use rand_distr::{Distribution, StandardNormal};
use std::path::Path;

pub const RATE: usize = 24_000;
const HOP: usize = 256;

pub struct Engine {
    zh: zh::Frontend,
    en: en::Frontend,
    ja: ja::Speaker,
    chinese: Session,
    english: Session,
    noise: Tensor<f32>,
}

fn session(env: &ort::environment::Environment, path: &Path) -> ort::Result<Session> {
    Session::builder(env)?
        .with_intra_threads(1)?
        .with_inter_threads(1)?
        .with_memory_pattern(false)?
        .with_execution_providers([ep::CPU::default().with_arena_allocator(false).build()])?
        .commit_from_file(path)
}

// Keep decimal points and titles inside a sentence. The frontend handles the punctuation.
fn sentences(text: &str) -> Vec<&str> {
    let mut start = 0;
    let mut parts = Vec::new();
    for (i, c) in text.char_indices() {
        let end = i + c.len_utf8();
        let next = text[end..].chars().next();
        if c == '.' && next.is_some_and(char::is_whitespace) {
            let word = text[start..i].split_whitespace().last().unwrap_or("");
            if word
                .split('.')
                .all(|part| part.len() == 1 && part.as_bytes()[0].is_ascii_alphabetic())
                || matches!(
                    word.to_ascii_lowercase().as_str(),
                    "dr" | "mr" | "ms" | "mrs" | "prof" | "st" | "jr" | "sr" | "vs"
                )
            {
                continue;
            }
        } else if !"。！？!?\r\n".contains(c) || next.is_some_and(|n| "。！？!?".contains(n))
        {
            continue;
        }
        parts.push(text[start..end].trim());
        start = end;
    }
    parts.push(text[start..].trim());
    parts.retain(|s| s.chars().any(char::is_alphanumeric));
    parts
}

impl Engine {
    pub fn new(root: &Path) -> Result<Self> {
        let env = ort::init_from(std::env::var("ORT_DYLIB_PATH")?)?.build()?;
        let mut rng = SmallRng::seed_from_u64(42);
        let data: Vec<f32> = StandardNormal
            .sample_iter(&mut rng)
            .take(3000 * HOP)
            .collect();
        Ok(Self {
            zh: zh::Frontend::new(root)?,
            en: en::Frontend::new(root)?,
            ja: ja::Speaker::new(root)?,
            chinese: session(&env, &root.join("zh/onnx/int8.onnx"))?,
            english: session(&env, &root.join("en/onnx/int8.onnx"))?,
            noise: Tensor::from_array(([1, data.len()], data))?,
        })
    }

    fn piece(
        &mut self,
        lang: &str,
        text: &str,
        emit: &mut dyn FnMut(&[f32]) -> Result<()>,
    ) -> Result<()> {
        if lang == "ja" {
            return emit(&self.ja.speak(text)?);
        }
        let phones = if lang == "zh" {
            self.zh.phones(text)?
        } else {
            self.en.phones(text)?
        };
        // Bound the decoder's working set even on a single unpunctuated input.
        if phones.len() > 128 {
            let middle = text.len() / 2;
            let boundary = text
                .char_indices()
                .filter(|(i, c)| *i > 0 && (c.is_whitespace() || "，,、；;：:".contains(*c)))
                .min_by_key(|(i, _)| i.abs_diff(middle))
                .map(|(i, c)| i + c.len_utf8());
            let at = boundary
                .filter(|&i| i < text.len())
                .or_else(|| (lang == "zh").then(|| text.ceil_char_boundary(middle)));
            let Some(at) = at.filter(|&i| i > 0 && i < text.len()) else {
                bail!("单词过长，请添加空格或标点。");
            };
            for part in [text[..at].trim(), text[at..].trim()] {
                if part.chars().any(char::is_alphanumeric) {
                    self.piece(lang, part, emit)?;
                }
            }
            return Ok(());
        }
        let model = if lang == "zh" {
            &mut self.chinese
        } else {
            &mut self.english
        };
        let (tokens, stress): (Vec<_>, Vec<_>) = phones.into_iter().unzip();
        let result = model.run(ort::inputs![
            "tokens" => Tensor::from_array(([1,tokens.len()],tokens))?,
            "stress" => Tensor::from_array(([1,stress.len()],stress))?,
            "voice" => Tensor::from_array(([1], vec![0_i64]))?,
            "speed" => Tensor::from_array(([1], vec![1_f32]))?,
            "pitch_shift" => Tensor::from_array(([1], vec![0_f32]))?,
            "pitch_range" => Tensor::from_array(([1], vec![1_f32]))?,
            "noise" => &self.noise,
        ])?;
        let (_, samples) = result["audio"].try_extract_tensor::<f32>()?;
        emit(samples)
    }

    pub fn synthesize(
        &mut self,
        lang: &str,
        text: &str,
        mut send: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<Vec<u8>> {
        let mut wav = vec![0u8; 44];
        for sentence in sentences(text) {
            let finished;
            let sentence = if lang != "ja" && sentence.ends_with(char::is_alphanumeric) {
                finished = format!("{sentence}.");
                &finished
            } else {
                sentence
            };
            self.piece(lang, sentence, &mut |pcm| {
                let start = wav.len();
                ensure!(
                    start + pcm.len() * 2 <= 44 + 30 * RATE * 2,
                    "语音超过单次 30 秒上限，请分段合成。"
                );
                ensure!(
                    !pcm.is_empty() && pcm.iter().all(|x| x.is_finite()),
                    "未生成有效音频。"
                );
                let peak = pcm.iter().fold(0.99f32, |peak, x| peak.max(x.abs()));
                let gain = 32768.0 * 0.99 / peak;
                wav.extend(
                    pcm.iter()
                        .flat_map(|&x| ((x * gain).round() as i16).to_le_bytes()),
                );
                send(&wav[start..])
            })?;
        }
        ensure!(wav.len() > 44, "请输入可朗读的文本。");
        let size = wav.len() as u32;
        wav[..44].copy_from_slice(
            b"RIFF....WAVEfmt \x10\0\0\0\x01\0\x01\0\xc0\x5d\0\0\x80\xbb\0\0\x02\0\x10\0data....",
        );
        wav[4..8].copy_from_slice(&(size - 8).to_le_bytes());
        wav[40..44].copy_from_slice(&(size - 44).to_le_bytes());
        Ok(wav)
    }
}

#[test]
fn sentence_boundaries() {
    assert_eq!(
        sentences("Dr. Lee paid $3.14. Hello!?\n你好。今日は。"),
        ["Dr. Lee paid $3.14.", "Hello!?", "你好。", "今日は。"]
    );
}
