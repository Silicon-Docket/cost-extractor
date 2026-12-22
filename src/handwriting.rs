//! Optional offline handwriting recognition, used only as a second opinion.
//!
//! A TrOCR model exported to ONNX can read handwriting, but badly: measured
//! against handwriting-style renderings of dollar amounts it got 5 of 20 right.
//! So this never produces a value. It produces a *second reading* shown beside
//! Tesseract's in the review pane, where a human decides.
//!
//! The model is not bundled. `is_available()` is False in every packaged build
//! unless someone deliberately vendors one; see the README.

use std::path::{Path, PathBuf};

use image::RgbImage;

pub const REQUIRED_FILES: [&str; 3] = [
    "encoder_model_quantized.onnx",
    "decoder_model_quantized.onnx",
    "tokenizer.json",
];

fn dev_project_root() -> Option<PathBuf> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    if !manifest.join("Cargo.toml").exists() {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    if exe.starts_with(manifest.join("target")) {
        Some(manifest.to_path_buf())
    } else {
        None
    }
}

fn packaged_model_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe_dir = exe.parent()?;
    let direct = exe_dir.join("trocr");
    if direct.is_dir() {
        return Some(direct);
    }
    if let Some(contents) = exe_dir.parent() {
        let resources = contents.join("Resources").join("trocr");
        if resources.is_dir() {
            return Some(resources);
        }
    }
    None
}

/// Where a vendored handwriting model lives. Mirrors
/// `ocr_setup::get_tesseract_dir` so a packaged build finds it the same way.
pub fn get_model_dir() -> PathBuf {
    if let Some(dev_root) = dev_project_root() {
        return dev_root.join("vendor").join("trocr");
    }
    if let Some(packaged) = packaged_model_dir() {
        return packaged;
    }
    std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|p| p.join("trocr")))
        .unwrap_or_else(|| PathBuf::from("vendor").join("trocr"))
}

/// True only when a complete model is present in `model_dir`.
pub fn model_files_present(model_dir: &Path) -> bool {
    REQUIRED_FILES
        .iter()
        .all(|name| model_dir.join(name).is_file())
}

/// True only when a complete model is present.
pub fn is_available() -> bool {
    model_files_present(&get_model_dir())
}

pub fn reset_cache() {
    imp::reset_cache();
}

/// Reads one cropped line of handwriting, or None if it can't.
pub fn read_line(image: &RgbImage) -> Option<String> {
    imp::read_line(image)
}

/// Whether two readings differ in the only way that matters: the number.
///
/// Compares digits alone. One extra *leading* digit on the second opinion is
/// forgiven, because this model's signature failure is reading the leading
/// `$` as a digit.
pub fn disagrees(primary: &str, second_opinion: Option<&str>) -> bool {
    let Some(second) = second_opinion else {
        return false;
    };
    if second.is_empty() {
        return false;
    }
    let digits = |s: &str| -> String { s.chars().filter(|c| c.is_ascii_digit()).collect() };
    let expected = digits(primary);
    let actual = digits(second);
    if expected == actual {
        return false;
    }
    let without_leading = actual.get(1..).unwrap_or("");
    without_leading != expected
}

#[cfg(not(feature = "handwriting"))]
mod imp {
    use image::RgbImage;

    pub fn reset_cache() {}

    pub fn read_line(_image: &RgbImage) -> Option<String> {
        None
    }
}

#[cfg(feature = "handwriting")]
mod imp {
    // The ONNX feature is deliberately optional; see README. When enabled the
    // encoder/decoder/tokenizer are loaded lazily and cached.
    use std::sync::Mutex;

    use image::RgbImage;
    use tokenizers::Tokenizer;

    use super::{REQUIRED_FILES, get_model_dir, is_available};

    struct Loaded {
        _env: ort::environment::Environment,
        encoder: ort::session::Session,
        decoder: ort::session::Session,
        tokenizer: Tokenizer,
    }

    static CACHE: Mutex<Option<Option<Loaded>>> = Mutex::new(None);

    pub fn reset_cache() {
        *CACHE.lock().unwrap() = None;
    }

    fn with_loaded<R>(f: impl FnOnce(&mut Loaded) -> R) -> Option<R> {
        let mut guard = CACHE.lock().ok()?;
        if guard.is_none() {
            *guard = Some(load());
        }
        guard.as_mut().and_then(|opt| opt.as_mut()).map(f)
    }

    fn load() -> Option<Loaded> {
        if !is_available() {
            return None;
        }
        let dir = get_model_dir();
        if !REQUIRED_FILES.iter().all(|name| dir.join(name).is_file()) {
            return None;
        }
        let env = ort::init().build().ok()?;
        let encoder = ort::session::Session::builder(&env)
            .ok()?
            .commit_from_file(dir.join("encoder_model_quantized.onnx"))
            .ok()?;
        let decoder = ort::session::Session::builder(&env)
            .ok()?
            .commit_from_file(dir.join("decoder_model_quantized.onnx"))
            .ok()?;
        let tokenizer = Tokenizer::from_file(dir.join("tokenizer.json")).ok()?;
        Some(Loaded {
            _env: env,
            encoder,
            decoder,
            tokenizer,
        })
    }

    pub fn read_line(image: &RgbImage) -> Option<String> {
        with_loaded(|loaded| run(loaded, image)).flatten()
    }

    fn run(loaded: &mut Loaded, image: &RgbImage) -> Option<String> {
        const INPUT_SIZE: u32 = 384;
        const MAX_TOKENS: usize = 24;
        const START_TOKEN: i64 = 2;
        const EOS_TOKEN: i64 = 2;

        let resized = image::imageops::resize(
            image,
            INPUT_SIZE,
            INPUT_SIZE,
            image::imageops::FilterType::Triangle,
        );
        let mut pixels = vec![0f32; 3 * (INPUT_SIZE * INPUT_SIZE) as usize];
        let plane = (INPUT_SIZE * INPUT_SIZE) as usize;
        for (x, y, p) in resized.enumerate_pixels() {
            let idx = (y * INPUT_SIZE + x) as usize;
            for c in 0..3 {
                let v = p[c] as f32 / 255.0;
                pixels[c * plane + idx] = (v - 0.5) / 0.5;
            }
        }
        let input = ort::value::Tensor::from_array((
            vec![1i64, 3, INPUT_SIZE as i64, INPUT_SIZE as i64],
            pixels,
        ))
        .ok()?;

        let loaded = &mut *loaded;
        let encoder = &mut loaded.encoder;
        let decoder = &mut loaded.decoder;
        let tokenizer = &loaded.tokenizer;

        let hidden = encoder.run(ort::inputs!["pixel_values" => input]).ok()?;
        let hidden_value = hidden.get("last_hidden_state")?;

        let mut ids: Vec<i64> = vec![START_TOKEN];
        for _ in 0..MAX_TOKENS {
            let input_ids =
                ort::value::Tensor::from_array((vec![1i64, ids.len() as i64], ids.clone())).ok()?;
            let logits = decoder
                .run(ort::inputs![
                    "input_ids" => input_ids,
                    "encoder_hidden_states" => hidden_value
                ])
                .ok()?;
            let logits_value = logits.get("logits")?;
            let (shape, data) = logits_value.try_extract_tensor::<f32>().ok()?;
            let vocab = (*shape.last()?) as usize;
            let offset = data.len().checked_sub(vocab)?;
            let last = &data[offset..];
            let next = last
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
                .map(|(i, _)| i as i64)?;
            if next == EOS_TOKEN && ids.len() > 1 {
                break;
            }
            ids.push(next);
        }
        let decode_ids: Vec<u32> = ids[1..].iter().map(|&i| i as u32).collect();
        let decoded = tokenizer.decode(&decode_ids, false).ok()?;
        let cleaned = decoded.trim().to_string();
        if cleaned.is_empty() {
            None
        } else {
            Some(cleaned)
        }
    }
}
